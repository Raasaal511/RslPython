//! HTTP server.
//!
//! Every worker thread owns one interpreter and one event loop. A request runs as a fiber, and
//! `await` parks only that fiber, so a worker serves many waiting requests at once.

use std::cell::RefCell;
use std::convert::Infallible;
use std::net::TcpListener;
use std::rc::Rc;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::header::{CONTENT_TYPE, HeaderName, HeaderValue};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use rsl_diagnostics::print_diagnostics;
use tokio::sync::Semaphore;
use tokio::task::{JoinSet, LocalSet, spawn_blocking, spawn_local};

use crate::builtins::{integer, option, text};
use crate::dict::Dict;
use crate::error::{Raise, Result, http_error, type_error, value_error};
use crate::http::{Finished, Pending, optional_integer, pool_cap};
use crate::interp::{Step, Vm};
use crate::json::{self, Style};
use crate::modules::Output;
use crate::task::{Failure, STACK, worker_limit};
use crate::value::Value;
use crate::wire::Snapshot;

/// Largest request body.
const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;
/// A client must send its headers, and later its body, within this time.
const READ_TIMEOUT: Duration = Duration::from_secs(15);

type Reply = Response<Full<Bytes>>;

/// Starts the server and blocks the caller.
pub fn serve(vm: &mut Vm, args: &[Value]) -> Result {
    let function = match &args[0] {
        Value::Function(function) => Some((function, 1)),
        Value::Method(method) => match &method.function {
            Value::Function(function) => Some((function, 2)),
            _ => None,
        },
        _ => None,
    };
    let is_handler = function.is_some_and(|(function, params)| {
        let chunk = &function.code.linked.chunk;
        chunk.is_async && chunk.params.len() == params
    });
    if !is_handler {
        return Err(type_error("serve() expected async def handler(req)"));
    }
    let port = u16::try_from(integer(&args[1], "serve() port")?)
        .map_err(|_| value_error("serve() expected a port from 0 to 65535"))?;
    let host = option(args, 2)
        .map(|host| text(host, "serve() host").map(|host| host.to_string()))
        .transpose()?
        .unwrap_or_else(|| "127.0.0.1".to_string());
    let workers = optional_integer(args, 3, "serve() workers")?
        .and_then(|workers| usize::try_from(workers).ok())
        .filter(|workers| *workers > 0)
        .unwrap_or_else(worker_limit);
    let program = Arc::new(Snapshot::program(vm, &args[..1])?);
    let failed =
        |error: std::io::Error| http_error(format!("cannot listen on {host}:{port}: {error}"));
    let listener = TcpListener::bind((host.as_str(), port)).map_err(failed)?;
    vm.output.flush();
    let cpu = Arc::new(Semaphore::new(worker_limit()));
    let mut handles = Vec::new();
    for _ in 0..workers {
        let listener = listener.try_clone().map_err(failed)?;
        // On Windows a copy does not inherit this mode from the original.
        listener.set_nonblocking(true).map_err(failed)?;
        let program = Arc::clone(&program);
        let cpu = Arc::clone(&cpu);
        let handle = thread::Builder::new()
            .name("rslpython-http".to_string())
            .stack_size(STACK)
            .spawn(move || run_worker(listener, &program, cpu))
            .map_err(failed)?;
        handles.push(handle);
    }
    for handle in handles {
        match handle.join() {
            Ok(result) => result.map_err(failed)?,
            Err(_) => return Err(http_error("server worker stopped")),
        }
    }
    Ok(Value::None)
}

struct Worker {
    vm: RefCell<Vm>,
    handler: Value,
    /// Limits CPU tasks of all workers together.
    cpu: Arc<Semaphore>,
}

fn run_worker(
    listener: TcpListener,
    program: &Snapshot,
    cpu: Arc<Semaphore>,
) -> std::io::Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .thread_stack_size(STACK)
        .build()?;
    let (vm, roots) = program.restore(Output::stdout());
    let worker = Rc::new(Worker {
        vm: RefCell::new(vm),
        handler: roots.into_iter().next().unwrap_or(Value::None),
        cpu,
    });
    LocalSet::new().block_on(&runtime, async move {
        let listener = tokio::net::TcpListener::from_std(listener)?;
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                // Usually the process ran out of file descriptors; wait for some to close.
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            };
            let _ = stream.set_nodelay(true);
            let worker = Rc::clone(&worker);
            spawn_local(async move {
                let service = service_fn(move |request| {
                    let worker = Rc::clone(&worker);
                    async move { Ok::<_, Infallible>(worker.respond(request).await) }
                });
                // A broken connection concerns only its own client.
                let _ = http1::Builder::new()
                    .timer(TokioTimer::new())
                    .header_read_timeout(READ_TIMEOUT)
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
        }
    })
}

impl Worker {
    async fn respond(&self, request: Request<Incoming>) -> Reply {
        let request = match read_request(request).await {
            Ok(request) => request,
            Err((status, message)) => return plain(status, message),
        };
        match self.run(request).await {
            Ok(value) => match self.reply(&value) {
                Ok(reply) => reply,
                Err(raised) => self.failed(raised),
            },
            Err(raised) => self.failed(raised),
        }
    }

    /// Runs the handler. The interpreter is borrowed only between waits.
    async fn run(&self, request: Value) -> Result {
        let started = self
            .vm
            .borrow_mut()
            .start_call(&self.handler, vec![request])?;
        let mut fiber = match started {
            Ok(fiber) => fiber,
            Err(value) => return Ok(value),
        };
        fiber.can_park = true;
        let mut step = self.vm.borrow_mut().run(&mut fiber, None);
        while let Ok(Step::Parked(pending)) = step {
            self.vm.borrow_mut().output.flush();
            let finished = self.wait(pending).await;
            let result = finished
                .map(Finished::into_value)
                .map_err(Failure::into_raise);
            step = self.vm.borrow_mut().resume(&mut fiber, result);
        }
        let mut vm = self.vm.borrow_mut();
        vm.recycle(fiber);
        vm.output.flush();
        match step? {
            Step::Done(value) => Ok(value),
            Step::Parked(_) => Ok(Value::None),
        }
    }

    async fn wait(&self, pending: Pending) -> std::result::Result<Finished, Failure> {
        let stopped = |_| Failure::http("background thread stopped");
        match pending {
            Pending::Sleep(duration) => {
                tokio::time::sleep(duration).await;
                Ok(Finished::None)
            }
            Pending::One(request) => spawn_blocking(move || request.execute())
                .await
                .map_err(stopped)?
                .map(Finished::One),
            Pending::Many(requests) => {
                let limit = Arc::new(Semaphore::new(pool_cap()));
                let mut running = JoinSet::new();
                let mut responses: Vec<_> = requests.iter().map(|_| None).collect();
                for (index, request) in requests.into_iter().enumerate() {
                    let limit = Arc::clone(&limit);
                    running.spawn_local(async move {
                        let _permit = limit.acquire_owned().await;
                        (index, spawn_blocking(move || request.execute()).await)
                    });
                }
                while let Some(finished) = running.join_next().await {
                    let (index, response) = finished.map_err(stopped)?;
                    responses[index] = Some(response.map_err(stopped)??);
                }
                Ok(Finished::Many(responses.into_iter().flatten().collect()))
            }
            Pending::Task(job) => {
                let _permit = Arc::clone(&self.cpu).acquire_owned().await;
                spawn_blocking(move || job.execute())
                    .await
                    .map_err(stopped)?
                    .map(Finished::Task)
            }
        }
    }

    /// Logs an uncaught exception. The client only learns that something failed.
    fn failed(&self, raised: Box<Raise>) -> Reply {
        let text = self.vm.borrow_mut().describe_raise(&raised);
        let (diagnostic, source) = raised.into_diagnostic(text);
        if let Some(source) = source {
            print_diagnostics(&source, &[diagnostic]);
        } else {
            eprintln!("{}", diagnostic.message);
        }
        plain(StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error")
    }

    fn reply(&self, value: &Value) -> Result<Reply> {
        if let Value::Dict(items) = value {
            let items = items.borrow();
            let status = items.get_str("status");
            let body = items.get_str("body");
            if body.is_some() || matches!(status, Some(Value::Int(_))) {
                let status = match status {
                    None => StatusCode::OK,
                    Some(status) => u16::try_from(integer(status, "response status")?)
                        .ok()
                        .and_then(|status| StatusCode::from_u16(status).ok())
                        .ok_or_else(|| value_error("response status must be from 100 to 999"))?,
                };
                let mut reply = self.body(status, body.unwrap_or(&Value::None))?;
                if let Some(headers) = items.get_str("headers") {
                    let Value::Dict(headers) = headers else {
                        return Err(type_error("response headers must be a dict"));
                    };
                    for (name, value) in headers.borrow().iter() {
                        let name = text(name, "header name")?;
                        let value = self.vm.borrow_mut().str(value)?;
                        let name = HeaderName::from_bytes(name.as_bytes());
                        let value = HeaderValue::from_str(&value);
                        let (Ok(name), Ok(value)) = (name, value) else {
                            return Err(value_error("invalid response header"));
                        };
                        reply.headers_mut().insert(name, value);
                    }
                }
                return Ok(reply);
            }
        }
        self.body(StatusCode::OK, value)
    }

    /// Strings are sent as text and containers as JSON.
    fn body(&self, status: StatusCode, value: &Value) -> Result<Reply> {
        Ok(match value {
            Value::None => plain(status, ""),
            Value::Str(text) => plain(status, text),
            Value::Dict(_) | Value::List(_) | Value::Tuple(_) => {
                let mut reply = Response::new(Full::from(json::encode(value, Style::Compact)?));
                *reply.status_mut() = status;
                reply
                    .headers_mut()
                    .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
                reply
            }
            other => {
                let text = self.vm.borrow_mut().str(other)?;
                plain(status, &text)
            }
        })
    }
}

fn plain(status: StatusCode, text: &str) -> Reply {
    let mut reply = Response::new(Full::from(text.to_string()));
    *reply.status_mut() = status;
    reply.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    reply
}

async fn read_request(
    request: Request<Incoming>,
) -> std::result::Result<Value, (StatusCode, &'static str)> {
    let (parts, body) = request.into_parts();
    let read = tokio::time::timeout(READ_TIMEOUT, Limited::new(body, MAX_BODY_BYTES).collect());
    let body = match read.await {
        Err(_) => return Err((StatusCode::REQUEST_TIMEOUT, "Request Timeout")),
        Ok(Err(error)) if error.is::<LengthLimitError>() => {
            return Err((StatusCode::PAYLOAD_TOO_LARGE, "Payload Too Large"));
        }
        Ok(Err(_)) => return Err((StatusCode::BAD_REQUEST, "Bad Request")),
        Ok(Ok(body)) => body.to_bytes(),
    };
    let Ok(body) = std::str::from_utf8(&body) else {
        return Err((StatusCode::BAD_REQUEST, "The body must be UTF-8"));
    };
    let mut headers = Dict::default();
    for (name, value) in &parts.headers {
        if let Ok(value) = value.to_str() {
            headers.insert_str(name.as_str(), Value::str(value));
        }
    }
    let mut query = Dict::default();
    for pair in parts.uri.query().unwrap_or("").split('&') {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        if !name.is_empty() {
            query.insert_str(&decode(name, true), Value::str(decode(value, true)));
        }
    }
    let mut out = Dict::default();
    out.insert_str("method", Value::str(parts.method.as_str()));
    out.insert_str("path", Value::str(decode(parts.uri.path(), false)));
    out.insert_str("query", Value::dict(query));
    out.insert_str("headers", Value::dict(headers));
    out.insert_str("body", Value::str(body));
    Ok(Value::dict(out))
}

/// Decodes percent escapes. Invalid ones stay as they are.
fn decode(text: &str, plus_is_space: bool) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let escaped = (bytes[index] == b'%')
            .then(|| text.get(index + 1..index + 3))
            .flatten()
            .and_then(|digits| u8::from_str_radix(digits, 16).ok());
        if let Some(byte) = escaped {
            out.push(byte);
            index += 3;
            continue;
        }
        out.push(if bytes[index] == b'+' && plus_is_space {
            b' '
        } else {
            bytes[index]
        });
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_escapes() {
        assert_eq!(decode("a%20b+c", true), "a b c");
        assert_eq!(decode("%D0%9F+%zz%", false), "П+%zz%");
    }
}
