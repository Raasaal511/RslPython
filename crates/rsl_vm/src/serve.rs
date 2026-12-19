//! Incoming HTTP server. Each request runs in its own VM.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use rsl_bytecode::ModuleBytecode;
use rsl_diagnostics::{Diagnostic, ErrorCode, Span};

use crate::http::{self, PendingJob};
use crate::task::worker_limit;
use crate::wire::{SendValue, restore, snapshot};
use crate::{HandlerProgress, Value, Vm};

/// Starts the server and blocks the caller.
pub fn serve(vm: &Vm, args: &[Value], span: Span) -> Result<Value, Diagnostic> {
    if args.len() != 2 {
        return Err(Diagnostic::error(
            ErrorCode::ArityMismatch,
            "serve() takes a handler and a port",
            span,
        ));
    }
    let Value::Function(function) = args[0] else {
        return Err(Diagnostic::error(
            ErrorCode::TypeError,
            "serve() expected an async function",
            span,
        ));
    };
    let Some(chunk) = vm.module.functions.get(function as usize) else {
        return Err(Diagnostic::error(
            ErrorCode::TypeError,
            "serve() expected an async function",
            span,
        ));
    };
    if !chunk.is_async || chunk.arity != 1 {
        return Err(Diagnostic::error(
            ErrorCode::TypeError,
            "serve() expected async def handler(req)",
            span,
        ));
    }
    let port = match args[1] {
        Value::Int(port) if (0..=65535).contains(&port) => port as u16,
        _ => {
            return Err(Diagnostic::error(
                ErrorCode::TypeError,
                "serve() expected a port",
                span,
            ));
        }
    };
    let listener = TcpListener::bind(("127.0.0.1", port)).map_err(|error| {
        Diagnostic::error(
            ErrorCode::HttpError,
            format!("cannot listen on port {port}: {error}"),
            span,
        )
    })?;
    let module = vm.module.clone();
    let globals = copy_globals(vm, span);
    let workers = worker_limit();
    let mut senders = Vec::new();
    for _ in 0..workers {
        let (sender, receiver) = mpsc::channel();
        senders.push(sender);
        let module = module.clone();
        let globals = globals.clone();
        thread::spawn(move || worker_loop(receiver, module, globals, function));
    }
    let mut next = 0usize;
    for stream in listener.incoming() {
        let Ok(stream) = stream else {
            continue;
        };
        let sender = &senders[next % senders.len()];
        next = next.wrapping_add(1);
        let _ = sender.send(stream);
    }
    Ok(Value::None)
}

fn copy_globals(vm: &Vm, span: Span) -> Vec<(String, SendValue)> {
    let mut globals = Vec::new();
    for (name, value) in vm.globals.names.iter().zip(vm.globals.values.iter()) {
        let Some(value) = value else {
            continue;
        };
        if let Ok(copied) = snapshot(value, span) {
            globals.push((name.clone(), copied));
        }
    }
    globals
}

enum WorkerEvent {
    Request(TcpStream),
    HttpDone(usize, Result<ValueReady, String>),
}

enum ValueReady {
    One(http::FinishedResponse),
    Many(Vec<http::FinishedResponse>),
}

struct LiveRequest {
    stream: TcpStream,
    vm: Vm,
}

fn worker_loop(
    requests: Receiver<TcpStream>,
    module: ModuleBytecode,
    globals: Vec<(String, SendValue)>,
    function: u16,
) {
    let (events, inbox) = mpsc::channel();
    let accept = events.clone();
    thread::spawn(move || {
        while let Ok(stream) = requests.recv() {
            if accept.send(WorkerEvent::Request(stream)).is_err() {
                break;
            }
        }
    });
    let mut state = WorkerState {
        live: HashMap::new(),
        ready: Vec::new(),
        next_id: 1,
        module,
        globals,
        function,
    };
    loop {
        if state.ready.is_empty() {
            let Ok(event) = inbox.recv() else {
                return;
            };
            state.handle(event);
        }
        while let Ok(event) = inbox.try_recv() {
            state.handle(event);
        }
        let Some(id) = state.ready.pop() else {
            continue;
        };
        let Some(task) = state.live.get_mut(&id) else {
            continue;
        };
        match task.vm.continue_handler() {
            Ok(HandlerProgress::Done(value)) => {
                let _ = write_response(&mut task.stream, &value);
                state.live.remove(&id);
            }
            Ok(HandlerProgress::Parked(job)) => {
                submit_job(id, job, events.clone());
            }
            Err(diagnostic) => {
                let _ = write_error(&mut task.stream, &diagnostic.message);
                state.live.remove(&id);
            }
        }
    }
}

struct WorkerState {
    live: HashMap<usize, LiveRequest>,
    ready: Vec<usize>,
    next_id: usize,
    module: ModuleBytecode,
    globals: Vec<(String, SendValue)>,
    function: u16,
}

impl WorkerState {
    fn handle(&mut self, event: WorkerEvent) {
        match event {
            WorkerEvent::Request(mut stream) => {
                let Ok(request) = read_request(&mut stream) else {
                    let _ = write_error(&mut stream, "bad request");
                    return;
                };
                let mut vm = Vm::empty();
                vm.install_module(self.module.clone());
                for (name, value) in &self.globals {
                    let slot = vm.globals.slot(name);
                    let _ =
                        vm.globals
                            .store_slot(slot, restore(value.clone()), false, Span::point(0));
                }
                vm.install_builtin_modules();
                vm.bind_globals();
                vm.park_async = true;
                if vm.start_handler(self.function, request).is_err() {
                    let _ = write_error(&mut stream, "handler failed to start");
                    return;
                }
                let id = self.next_id;
                self.next_id += 1;
                self.live.insert(id, LiveRequest { stream, vm });
                self.ready.push(id);
            }
            WorkerEvent::HttpDone(id, result) => {
                let Some(task) = self.live.get_mut(&id) else {
                    return;
                };
                match result {
                    Ok(ValueReady::One(response)) => {
                        task.vm.resume_value = Some(http::response_value(response));
                        self.ready.push(id);
                    }
                    Ok(ValueReady::Many(responses)) => {
                        let values = responses.into_iter().map(http::response_value).collect();
                        task.vm.resume_value = Some(Value::List(std::rc::Rc::new(
                            std::cell::RefCell::new(values),
                        )));
                        self.ready.push(id);
                    }
                    Err(message) => {
                        let _ = write_error(&mut task.stream, &message);
                        self.live.remove(&id);
                    }
                }
            }
        }
    }
}

fn submit_job(id: usize, job: PendingJob, events: Sender<WorkerEvent>) {
    thread::spawn(move || {
        let result = match job {
            PendingJob::One(request) => http::execute_prepared(&request).map(ValueReady::One),
            PendingJob::Many(requests) => {
                http::execute_prepared_batch(requests).map(ValueReady::Many)
            }
        };
        let _ = events.send(WorkerEvent::HttpDone(id, result));
    });
}

fn read_request(stream: &mut TcpStream) -> Result<Value, String> {
    let mut buf = Vec::new();
    let mut chunk = [0_u8; 1024];
    loop {
        let read = stream.read(&mut chunk).map_err(|error| error.to_string())?;
        if read == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..read]);
        if buf.windows(4).any(|window| window == b"\r\n\r\n") {
            break;
        }
        if buf.len() > 64 * 1024 {
            return Err("request too large".to_string());
        }
    }
    let text = String::from_utf8_lossy(&buf);
    let mut lines = text.split("\r\n");
    let start = lines.next().unwrap_or("");
    let mut parts = start.split_whitespace();
    let method = parts.next().unwrap_or("GET").to_string();
    let path = parts.next().unwrap_or("/").to_string();
    let mut headers = Vec::new();
    for line in lines {
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.push((
                Value::Str(name.trim().into()),
                Value::Str(value.trim().into()),
            ));
        }
    }
    let body = text.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
    let request = vec![
        (Value::Str("method".into()), Value::Str(method.into())),
        (Value::Str("path".into()), Value::Str(path.into())),
        (
            Value::Str("headers".into()),
            Value::Dict(std::rc::Rc::new(std::cell::RefCell::new(headers))),
        ),
        (Value::Str("body".into()), Value::Str(body.into())),
    ];
    Ok(Value::Dict(std::rc::Rc::new(std::cell::RefCell::new(
        request,
    ))))
}

fn write_response(stream: &mut TcpStream, value: &Value) -> Result<(), String> {
    let (status, body) = match value {
        Value::Str(text) => (200, text.to_string()),
        Value::Dict(items) => {
            let mut status = 200;
            let mut body = String::new();
            for (key, value) in items.borrow().iter() {
                let Value::Str(name) = key else {
                    continue;
                };
                if name.as_ref() == "status"
                    && let Value::Int(code) = value
                {
                    status = *code;
                }
                if name.as_ref() == "body" {
                    body = value.to_string();
                }
            }
            (status, body)
        }
        other => (200, other.to_string()),
    };
    let response = format!(
        "HTTP/1.1 {status} OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream
        .write_all(response.as_bytes())
        .map_err(|error| error.to_string())
}

fn write_error(stream: &mut TcpStream, message: &str) -> Result<(), String> {
    let body = message.to_string();
    let response = format!(
        "HTTP/1.1 500 Internal Server Error\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream
        .write_all(response.as_bytes())
        .map_err(|error| error.to_string())
}
