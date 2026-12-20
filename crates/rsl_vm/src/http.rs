//! HTTP client objects and work that `await` can wait for.

use std::any::Any;
use std::cell::RefCell;
use std::fmt::Write as _;
use std::rc::Rc;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use ::bytes::Bytes;
use ureq::{Agent, ResponseExt};

use crate::builtins::{given, integer, natives, option, text};
use crate::bytes;
use crate::dict::Dict;
use crate::error::{Result, http_error, type_error, value_error};
use crate::interp::{Vm, bind_method};
use crate::json::{self, Style};
use crate::postgres;
use crate::regex::{self, MatchData, Pattern};
use crate::serve;
use crate::shape;
use crate::stream;
use crate::task::{Failure, Job};
use crate::value::{BuiltinType, Native, Value};
use crate::wire::Snapshot;

const DEFAULT_TIMEOUT_SECS: u64 = 30;
/// Largest response body.
const MAX_BODY_BYTES: u64 = 8 * 1024 * 1024;

/// Functions of the `http` module.
pub static FUNCTIONS: &[Native] = natives! {
    "Client"("base") 0 |_, args| {
        let base = option(args, 0)
            .map(|base| text(base, "Client() base URL").map(|base| base.to_string()))
            .transpose()?
            .unwrap_or_default();
        if !base.is_empty() && !is_web_url(&base) {
            return Err(http_error("Client base URL must start with http:// or https://"));
        }
        Ok(client_value(ClientState::new(base)))
    };
    "Request"("method", "url") 2 |_, args| new_request(args);
    "decode"("text") 1 |_, args| json::decode(&text(&args[0], "decode()")?);
    "encode"("value") 1 |_, args| json::encode(&args[0], Style::Compact).map(Value::str);
    "get"("url", "query") 1 |vm, args| {
        let request = simple_request("GET", args)?;
        vm.send(&ClientState::new(String::new()), request)
    };
    "post"("url", "body") 1 |vm, args| {
        let request = simple_request("POST", args)?;
        vm.send(&ClientState::new(String::new()), request)
    };
    "serve"("handler", "port", "host", "workers", "grace") 2 serve::serve;
};

static CLIENT: &[Native] = natives! {
    "all"("self", "urls") 2 |vm, args| {
        let client = this_client(args)?;
        let requests = vm
            .collect(&args[1])?
            .iter()
            .map(|url| {
                let request = RequestState::new("GET", &text(url, "all()")?);
                client.prepare(&request)
            })
            .collect::<Result<_>>()?;
        vm.pending(Pending::Many(requests))
    };
    "delete"("self", "url", "query") 2 |vm, args| method(vm, "DELETE", args);
    "get"("self", "url", "query") 2 |vm, args| method(vm, "GET", args);
    "head"("self", "url", "query") 2 |vm, args| method(vm, "HEAD", args);
    "header"("self", "name", "value") 3 |_, args| {
        let (name, value) = (text(&args[1], "header()")?, text(&args[2], "header()")?);
        if let HostData::Client(client) = &mut *this_host(args)?.data.borrow_mut() {
            set_header(&mut client.headers, &name, &value);
        }
        Ok(Value::None)
    };
    "patch"("self", "url", "body") 2 |vm, args| method(vm, "PATCH", args);
    "post"("self", "url", "body") 2 |vm, args| method(vm, "POST", args);
    "put"("self", "url", "body") 2 |vm, args| method(vm, "PUT", args);
    "request"("self", "method", "url") 3 |_, args| new_request(&args[1..]);
    "send"("self", "request") 2 |vm, args| {
        let client = this_client(args)?;
        let request = match &args[1] {
            Value::Host(object) => match &*object.data.borrow() {
                HostData::Request(request) => Some(request.clone()),
                _ => None,
            },
            _ => None,
        };
        let request = request.ok_or_else(|| type_error("send() expected a Request"))?;
        vm.send(&client, request)
    };
    "timeout"("self", "seconds") 2 |_, args| {
        let seconds = timeout(&args[1])?;
        if let HostData::Client(client) = &mut *this_host(args)?.data.borrow_mut() {
            client.timeout_secs = seconds;
        }
        Ok(Value::None)
    };
};

static REQUEST: &[Native] = natives! {
    "body"("self", "data") 2 |_, args| {
        let body = match &args[1] {
            Value::Bytes(data) => data.to_vec(),
            data => text(data, "body()")?.as_bytes().to_vec(),
        };
        change_request(args, |request| request.body = Some(body))
    };
    "header"("self", "name", "value") 3 |_, args| {
        let (name, value) = (text(&args[1], "header()")?, text(&args[2], "header()")?);
        change_request(args, |request| set_header(&mut request.headers, &name, &value))
    };
    "json"("self", "value") 2 |_, args| {
        let body = json::encode(&args[1], Style::Compact)?;
        change_request(args, |request| request.set_json(body))
    };
    "query"("self", "name", "value") 3 |_, args| {
        let pair = (text(&args[1], "query()")?.to_string(), scalar(&args[2])?);
        change_request(args, |request| request.query.push(pair))
    };
    "timeout"("self", "seconds") 2 |_, args| {
        let seconds = timeout(&args[1])?;
        change_request(args, |request| request.timeout_secs = Some(seconds))
    };
};

static RESPONSE: &[Native] = natives! {
    "header"("self", "name") 2 |_, args| {
        let name = text(&args[1], "header()")?;
        with_response(args, |response| {
            let found = response
                .headers
                .iter()
                .find(|(known, _)| known.eq_ignore_ascii_case(&name))
                .map(|(_, value)| Value::str(value.as_str()));
            Ok(found.unwrap_or(Value::None))
        })
    };
    "json"("self", "type") 1 |vm, args| {
        let value = with_response(args, |response| {
            let text = std::str::from_utf8(&response.content).ok();
            text.and_then(|text| json::decode(text).ok())
                .ok_or_else(|| http_error("response is not JSON"))
        })?;
        match given(args, 1) {
            Some(kind) => shape::convert(vm, value, kind),
            None => Ok(value),
        }
    };
    "raise_for_status"("self") 1 |_, args| with_response(args, |response| {
        if (200..300).contains(&response.status) {
            Ok(args[0].clone())
        } else {
            Err(http_error(format!("HTTP {}", response.status)))
        }
    });
};

/// Native HTTP object.
#[derive(Debug)]
pub struct HostObject {
    data: RefCell<HostData>,
}

#[derive(Debug)]
enum HostData {
    Client(ClientState),
    Request(RequestState),
    Response(FinishedResponse),
    /// Pool or transaction of the `postgres` module.
    Database(postgres::Object),
    /// File opened by `open`, or a standard stream.
    File(Rc<stream::File>),
    /// Work that was not awaited yet.
    Pending(Option<Pending>),
    /// State of a native object of another module, such as a random generator or a hash.
    Opaque(Box<dyn Opaque>),
    /// Compiled pattern of the `re` module.
    Pattern(Arc<Pattern>),
    /// Result of a search of the `re` module.
    Match(Rc<MatchData>),
}

/// Native object whose state lives in Rust. It cannot be sent to another worker.
pub trait Opaque: Any + std::fmt::Debug {
    /// Type name.
    fn kind(&self) -> BuiltinType;
    /// Methods.
    fn methods(&self) -> &'static [Native];
    /// Reads a field that is not a method.
    fn field(&self, name: &str) -> Option<Value>;
    /// Gives access to the real type.
    fn as_any(&mut self) -> &mut dyn Any;
}

/// Wraps native state into a value.
pub fn opaque(state: impl Opaque) -> Value {
    host(HostData::Opaque(Box::new(state)))
}

/// Runs a function on the state of type `T`, or returns `None` for another value.
pub fn with_opaque<T: Opaque, R>(value: &Value, function: impl FnOnce(&mut T) -> R) -> Option<R> {
    let Value::Host(object) = value else {
        return None;
    };
    let mut data = object.data.borrow_mut();
    let HostData::Opaque(state) = &mut *data else {
        return None;
    };
    state.as_any().downcast_mut::<T>().map(function)
}

impl HostObject {
    /// Type name.
    pub fn kind(&self) -> BuiltinType {
        match &*self.data.borrow() {
            HostData::Client(_) => BuiltinType::Client,
            HostData::Request(_) => BuiltinType::Request,
            HostData::Response(_) => BuiltinType::Response,
            HostData::Database(object) => object.kind(),
            HostData::File(file) => file.kind(),
            HostData::Pending(_) => BuiltinType::Pending,
            HostData::Opaque(state) => state.kind(),
            HostData::Pattern(_) => BuiltinType::Pattern,
            HostData::Match(_) => BuiltinType::Match,
        }
    }

    /// Returns the file of a file object.
    pub fn file(&self) -> Option<Rc<stream::File>> {
        match &*self.data.borrow() {
            HostData::File(file) => Some(Rc::clone(file)),
            _ => None,
        }
    }

    /// Text of `repr`.
    pub fn describe(&self, vm: &mut Vm) -> Result<String> {
        if let Some(file) = self.file() {
            return file.describe(vm);
        }
        Ok(match &*self.data.borrow() {
            HostData::Pattern(pattern) => regex::pattern_repr(pattern),
            HostData::Match(found) => regex::match_repr(found),
            _ => format!("<{}>", self.kind().name()),
        })
    }

    /// Implements `object[index]`.
    pub fn subscript(&self, index: &Value) -> Result {
        match &*self.data.borrow() {
            HostData::Match(found) => regex::match_subscript(found, index),
            _ => Err(type_error(format!(
                "cannot index `{}` with `{}`",
                self.kind().name(),
                index.type_name()
            ))),
        }
    }

    /// Returns the part that another thread may use as well.
    pub fn shared(&self) -> Option<Shared> {
        match &*self.data.borrow() {
            HostData::Client(client) => Some(Shared::Client(client.clone())),
            HostData::Database(postgres::Object::Pool(pool)) => {
                Some(Shared::Pool(Arc::clone(pool)))
            }
            HostData::Pattern(pattern) => Some(Shared::Pattern(Arc::clone(pattern))),
            _ => None,
        }
    }

    /// Returns true for work that nobody has awaited.
    pub fn is_pending(&self) -> bool {
        matches!(&*self.data.borrow(), HostData::Pending(Some(_)))
    }
}

/// Object that every worker may use at the same time.
#[derive(Clone, Debug)]
pub enum Shared {
    /// HTTP client. Copies share connections and cookies.
    Client(ClientState),
    /// Connections to a database.
    Pool(Arc<postgres::Pool>),
    /// Compiled pattern.
    Pattern(Arc<Pattern>),
}

/// Client settings.
#[derive(Clone, Debug)]
pub struct ClientState {
    base: String,
    headers: Vec<(String, String)>,
    timeout_secs: u64,
    agent: Agent,
}

#[derive(Clone, Debug)]
struct RequestState {
    method: String,
    url: String,
    query: Vec<(String, String)>,
    headers: Vec<(String, String)>,
    body: Option<Vec<u8>>,
    timeout_secs: Option<u64>,
}

/// Request that can leave the interpreter thread.
#[derive(Clone, Debug)]
pub struct PreparedRequest {
    agent: Agent,
    method: String,
    url: String,
    headers: Vec<(String, String)>,
    body: Option<Vec<u8>>,
    timeout_secs: u64,
}

/// Received response.
#[derive(Clone, Debug)]
pub struct FinishedResponse {
    status: u16,
    url: String,
    headers: Vec<(String, String)>,
    content: Bytes,
}

/// Work that `await` can wait for without blocking other requests.
#[derive(Debug)]
pub enum Pending {
    /// One request.
    One(Box<PreparedRequest>),
    /// Several requests.
    Many(Vec<PreparedRequest>),
    /// Delay.
    Sleep(Duration),
    /// Call to a database.
    Database(Box<postgres::Call>),
    /// Function call in another worker.
    Task(Box<Job>),
}

/// Result of finished work.
#[derive(Debug)]
pub enum Finished {
    /// One response.
    One(FinishedResponse),
    /// Responses in request order.
    Many(Vec<FinishedResponse>),
    /// Nothing.
    None,
    /// Answer of a database.
    Database(postgres::Answer),
    /// Value returned by a worker.
    Task(Snapshot),
}

impl Finished {
    /// Converts the result into a value of this interpreter.
    pub fn into_value(self, vm: &mut Vm) -> Result {
        Ok(match self {
            Self::One(response) => response_value(response),
            Self::Many(responses) => {
                Value::list(responses.into_iter().map(response_value).collect())
            }
            Self::None => Value::None,
            Self::Database(answer) => return answer.into_value(vm),
            Self::Task(snapshot) => snapshot
                .into_values()
                .into_iter()
                .next()
                .unwrap_or(Value::None),
        })
    }
}

impl Vm {
    /// Returns work to `await` inside `async def`, or finishes it now elsewhere.
    pub fn pending(&mut self, pending: Pending) -> Result {
        if self.in_async {
            return Ok(host(HostData::Pending(Some(pending))));
        }
        self.output.flush();
        finish(pending)?.into_value(self)
    }

    fn send(&mut self, client: &ClientState, request: RequestState) -> Result {
        let request = client.prepare(&request)?;
        self.pending(Pending::One(Box::new(request)))
    }
}

/// Takes pending work out of a value.
pub fn take_pending(value: &Value) -> Option<Pending> {
    match value {
        Value::Host(object) => match &mut *object.data.borrow_mut() {
            HostData::Pending(pending) => pending.take(),
            _ => None,
        },
        _ => None,
    }
}

/// Finishes work on the current thread.
pub fn finish(pending: Pending) -> Result<Finished> {
    let finished = match pending {
        Pending::One(request) => request.execute().map(Finished::One),
        Pending::Many(requests) => execute_batch(&requests).map(Finished::Many),
        Pending::Sleep(duration) => {
            thread::sleep(duration);
            Ok(Finished::None)
        }
        Pending::Database(call) => call.finish(),
        Pending::Task(job) => thread::Builder::new()
            .stack_size(crate::task::STACK)
            .spawn(move || job.execute())
            .map_err(|error| Failure::http(error.to_string()))
            .and_then(|handle| {
                handle
                    .join()
                    .unwrap_or_else(|_| Err(Failure::http("worker thread panicked")))
            })
            .map(Finished::Task),
    };
    finished.map_err(Failure::into_raise)
}

fn execute_batch(
    requests: &[PreparedRequest],
) -> std::result::Result<Vec<FinishedResponse>, Failure> {
    let mut responses = Vec::with_capacity(requests.len());
    for chunk in requests.chunks(pool_cap()) {
        let finished = thread::scope(|scope| {
            // Every request has to start before the first join.
            #[allow(clippy::needless_collect)]
            let handles: Vec<_> = chunk
                .iter()
                .map(|request| scope.spawn(|| request.execute()))
                .collect();
            handles
                .into_iter()
                .map(|handle| {
                    handle
                        .join()
                        .unwrap_or_else(|_| Err(Failure::http("HTTP thread panicked")))
                })
                .collect::<std::result::Result<Vec<_>, _>>()
        })?;
        responses.extend(finished);
    }
    Ok(responses)
}

/// Requests that one `client.all` runs at the same time.
pub fn pool_cap() -> usize {
    std::env::var("RSLPYTHON_HTTP_POOL")
        .ok()
        .and_then(|value| value.parse().ok())
        .filter(|value| *value > 0)
        .unwrap_or(8)
}

/// Reads a field or method of an HTTP object.
pub fn attribute(_: &mut Vm, object: &Rc<HostObject>, name: &str) -> Result {
    let table = match &*object.data.borrow() {
        HostData::Client(_) => CLIENT,
        HostData::Request(_) => REQUEST,
        HostData::Database(object) => object.methods(),
        HostData::File(file) => {
            if let Some(value) = file.field(name) {
                return Ok(value);
            }
            stream::METHODS
        }
        HostData::Pattern(pattern) => return regex::pattern_attribute(object, pattern, name),
        HostData::Match(found) => return regex::match_attribute(object, found, name),
        HostData::Response(response) => {
            match name {
                "status" => return Ok(Value::Int(i64::from(response.status))),
                "ok" => return Ok(Value::Bool((200..300).contains(&response.status))),
                "url" => return Ok(Value::str(response.url.as_str())),
                "content" => return Ok(bytes::value(response.content.clone())),
                "text" => return Ok(Value::str(&*String::from_utf8_lossy(&response.content))),
                "headers" => {
                    let mut headers = Dict::default();
                    for (name, value) in &response.headers {
                        headers.insert_str(name, Value::str(value.as_str()));
                    }
                    return Ok(Value::dict(headers));
                }
                _ => {}
            }
            RESPONSE
        }
        HostData::Pending(_) => {
            return Err(type_error(format!(
                "use `await` before reading `{name}` of a network call"
            )));
        }
        HostData::Opaque(state) => {
            if let Some(field) = state.field(name) {
                return Ok(field);
            }
            state.methods()
        }
    };
    table
        .iter()
        .find(|native| native.name == name)
        .map(|native| bind_method(Value::Host(Rc::clone(object)), Value::Native(native)))
        .ok_or_else(|| {
            crate::error::raise(
                "AttributeError",
                format!(
                    "`{}` object has no attribute `{name}`",
                    object.kind().name()
                ),
            )
        })
}

// Requests --------------------------------------------------------------------------------------

impl ClientState {
    fn new(base: String) -> Self {
        Self {
            base,
            headers: Vec::new(),
            timeout_secs: DEFAULT_TIMEOUT_SECS,
            agent: Agent::config_builder()
                .http_status_as_error(false)
                .user_agent("RslPython/0.2")
                .max_redirects(8)
                .build()
                .into(),
        }
    }

    fn prepare(&self, request: &RequestState) -> Result<PreparedRequest> {
        let mut headers = self.headers.clone();
        for (name, value) in &request.headers {
            set_header(&mut headers, name, value);
        }
        Ok(PreparedRequest {
            agent: self.agent.clone(),
            method: request.method.clone(),
            url: append_query(&resolve_url(&self.base, &request.url)?, &request.query),
            headers,
            body: request.body.clone(),
            timeout_secs: request.timeout_secs.unwrap_or(self.timeout_secs),
        })
    }
}

impl RequestState {
    fn new(method: &str, url: &str) -> Self {
        Self {
            method: method.to_string(),
            url: url.to_string(),
            query: Vec::new(),
            headers: Vec::new(),
            body: None,
            timeout_secs: None,
        }
    }

    fn set_json(&mut self, body: String) {
        self.body = Some(body.into_bytes());
        set_header(&mut self.headers, "Content-Type", "application/json");
    }
}

impl PreparedRequest {
    /// Sends the request and reads the whole response.
    pub fn execute(&self) -> std::result::Result<FinishedResponse, Failure> {
        let failed = |error: ureq::Error| Failure::http(error.to_string());
        let mut builder = ureq::http::Request::builder()
            .method(self.method.as_str())
            .uri(&self.url);
        for (name, value) in &self.headers {
            builder = builder.header(name, value);
        }
        let timeout = Some(Duration::from_secs(self.timeout_secs));
        // A body-less POST still announces an empty body.
        let has_body =
            self.body.is_some() || matches!(self.method.as_str(), "POST" | "PUT" | "PATCH");
        let result = if has_body {
            let request = builder
                .body(self.body.clone().unwrap_or_default())
                .map_err(|error| Failure::http(error.to_string()))?;
            let request = self
                .agent
                .configure_request(request)
                .timeout_global(timeout)
                .allow_non_standard_methods(true)
                .build();
            self.agent.run(request)
        } else {
            let request = builder
                .body(())
                .map_err(|error| Failure::http(error.to_string()))?;
            let request = self
                .agent
                .configure_request(request)
                .timeout_global(timeout)
                .build();
            self.agent.run(request)
        };
        let mut response = result.map_err(failed)?;
        let headers = response
            .headers()
            .iter()
            .filter_map(|(name, value)| {
                Some((name.as_str().to_string(), value.to_str().ok()?.to_string()))
            })
            .collect();
        Ok(FinishedResponse {
            status: response.status().as_u16(),
            url: response.get_uri().to_string(),
            headers,
            content: response
                .body_mut()
                .with_config()
                .limit(MAX_BODY_BYTES)
                .read_to_vec()
                .map_err(failed)?
                .into(),
        })
    }
}

fn method(vm: &mut Vm, name: &str, args: &[Value]) -> Result {
    let client = this_client(args)?;
    let request = simple_request(name, &args[1..])?;
    vm.send(&client, request)
}

/// Builds a request from a URL and either a query dict or a body.
fn simple_request(method: &str, args: &[Value]) -> Result<RequestState> {
    let mut request = RequestState::new(method, &text(&args[0], "URL")?);
    let Some(extra) = option(args, 1) else {
        return Ok(request);
    };
    if !matches!(method, "POST" | "PUT" | "PATCH") {
        let Value::Dict(items) = extra else {
            return Err(type_error("query must be a dict"));
        };
        for (key, value) in items.borrow().iter() {
            let pair = (text(key, "query")?.to_string(), scalar(value)?);
            request.query.push(pair);
        }
        return Ok(request);
    }
    match extra {
        Value::Str(body) => request.body = Some(body.as_bytes().to_vec()),
        Value::Bytes(body) => request.body = Some(body.to_vec()),
        Value::Dict(_) | Value::List(_) => request.set_json(json::encode(extra, Style::Compact)?),
        value if json::is_object(value) => request.set_json(json::encode(value, Style::Compact)?),
        other => {
            return Err(type_error(format!(
                "request body must be str, bytes, dict, or list, found `{}`",
                other.type_name()
            )));
        }
    }
    Ok(request)
}

fn new_request(args: &[Value]) -> Result {
    let method = text(&args[0], "Request() method")?.to_ascii_uppercase();
    if !matches!(
        method.as_str(),
        "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD" | "OPTIONS"
    ) {
        return Err(http_error(format!("unsupported HTTP method `{method}`")));
    }
    let url = text(&args[1], "Request() URL")?;
    Ok(host(HostData::Request(RequestState::new(&method, &url))))
}

fn change_request(args: &[Value], change: impl FnOnce(&mut RequestState)) -> Result {
    if let HostData::Request(request) = &mut *this_host(args)?.data.borrow_mut() {
        change(request);
    }
    Ok(args[0].clone())
}

fn with_response(args: &[Value], read: impl FnOnce(&FinishedResponse) -> Result) -> Result {
    match &*this_host(args)?.data.borrow() {
        HostData::Response(response) => read(response),
        _ => Err(type_error("expected a Response")),
    }
}

fn this_host(args: &[Value]) -> Result<&Rc<HostObject>> {
    match &args[0] {
        Value::Host(object) => Ok(object),
        other => Err(type_error(format!(
            "expected an HTTP object, found `{}`",
            other.type_name()
        ))),
    }
}

/// Returns the file that a method was called on.
pub fn this_file(args: &[Value]) -> Result<Rc<stream::File>> {
    this_host(args)?
        .file()
        .ok_or_else(|| type_error("expected a file object"))
}

/// Wraps a file in an object of the program.
pub fn file_value(file: Rc<stream::File>) -> Value {
    host(HostData::File(file))
}

fn this_client(args: &[Value]) -> Result<ClientState> {
    match this_host(args)?.shared() {
        Some(Shared::Client(client)) => Ok(client),
        _ => Err(type_error("expected a Client")),
    }
}

/// Returns the pool or transaction that a method was called on.
pub fn this_database(args: &[Value]) -> Result<postgres::Object> {
    match &*this_host(args)?.data.borrow() {
        HostData::Database(object) => Ok(object.clone()),
        _ => Err(type_error("expected a Pool or a Transaction")),
    }
}

fn host(data: HostData) -> Value {
    Value::Host(Rc::new(HostObject {
        data: RefCell::new(data),
    }))
}

fn client_value(client: ClientState) -> Value {
    host(HostData::Client(client))
}

/// Creates an object of the `postgres` module.
pub fn database(object: postgres::Object) -> Value {
    host(HostData::Database(object))
}

/// Creates the object of another worker in this one.
pub fn host_value(shared: Shared) -> Value {
    match shared {
        Shared::Client(client) => client_value(client),
        Shared::Pool(pool) => database(postgres::Object::Pool(pool)),
        Shared::Pattern(pattern) => pattern_value(pattern),
    }
}

/// Creates a compiled pattern.
pub fn pattern_value(pattern: Arc<Pattern>) -> Value {
    host(HostData::Pattern(pattern))
}

/// Creates the result of a search.
pub fn match_value(found: MatchData) -> Value {
    host(HostData::Match(Rc::new(found)))
}

/// Returns the pattern in a value.
pub fn pattern_of(value: &Value) -> Option<Arc<Pattern>> {
    match value {
        Value::Host(object) => match &*object.data.borrow() {
            HostData::Pattern(pattern) => Some(Arc::clone(pattern)),
            _ => None,
        },
        _ => None,
    }
}

/// Returns the result of a search in a value.
pub fn match_of(value: &Value) -> Option<Rc<MatchData>> {
    match value {
        Value::Host(object) => match &*object.data.borrow() {
            HostData::Match(found) => Some(Rc::clone(found)),
            _ => None,
        },
        _ => None,
    }
}

fn response_value(response: FinishedResponse) -> Value {
    host(HostData::Response(response))
}

fn is_web_url(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

fn resolve_url(base: &str, url: &str) -> Result<String> {
    if is_web_url(url) {
        return Ok(url.to_string());
    }
    if url.contains("://") {
        return Err(http_error("only http and https URLs are allowed"));
    }
    if base.is_empty() {
        return Err(http_error("relative URL needs a Client base URL"));
    }
    Ok(format!(
        "{}/{}",
        base.trim_end_matches('/'),
        url.trim_start_matches('/')
    ))
}

fn append_query(url: &str, query: &[(String, String)]) -> String {
    let mut out = url.to_string();
    for (index, (name, value)) in query.iter().enumerate() {
        out.push(if index > 0 || url.contains('?') {
            '&'
        } else {
            '?'
        });
        percent_encode(&mut out, name);
        out.push('=');
        percent_encode(&mut out, value);
    }
    out
}

fn percent_encode(out: &mut String, value: &str) {
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
}

fn set_header(headers: &mut Vec<(String, String)>, name: &str, value: &str) {
    if let Some((_, existing)) = headers
        .iter_mut()
        .find(|(known, _)| known.eq_ignore_ascii_case(name))
    {
        *existing = value.to_string();
    } else {
        headers.push((name.to_string(), value.to_string()));
    }
}

fn timeout(value: &Value) -> Result<u64> {
    u64::try_from(integer(value, "timeout")?)
        .ok()
        .filter(|seconds| *seconds > 0)
        .ok_or_else(|| value_error("timeout must be a positive int"))
}

fn scalar(value: &Value) -> Result<String> {
    match value {
        Value::Str(text) => Ok(text.to_string()),
        Value::Int(number) => Ok(number.to_string()),
        Value::Float(number) => Ok(crate::format::float_repr(*number)),
        Value::Bool(value) => Ok(if *value { "True" } else { "False" }.to_string()),
        other => Err(type_error(format!(
            "expected a scalar value, found `{}`",
            other.type_name()
        ))),
    }
}

/// Reads an optional integer argument.
pub fn optional_integer(args: &[Value], index: usize, what: &str) -> Result<Option<i64>> {
    given(args, index)
        .map(|value| integer(value, what))
        .transpose()
}
