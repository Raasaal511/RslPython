//! HTTP client objects exposed by the `http` module.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::rc::Rc;
use std::time::Duration;

use rsl_diagnostics::{Diagnostic, ErrorCode, Span};
use serde_json::{Map, Number, Value as JsonValue};
use ureq::{Agent, ResponseExt};

use crate::Value;

const DEFAULT_TIMEOUT_SECS: u64 = 30;
const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;

/// Kind of native HTTP object.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostKind {
    /// Reusable client with defaults and cookies.
    Client,
    /// Mutable request builder.
    Request,
    /// Completed response.
    Response,
    /// HTTP work waiting for `await`.
    Pending,
}

impl HostKind {
    /// Runtime type name.
    #[must_use]
    pub const fn type_name(self) -> &'static str {
        match self {
            Self::Client => "Client",
            Self::Request => "Request",
            Self::Response => "Response",
            Self::Pending => "Pending",
        }
    }
}

/// Native HTTP object.
#[derive(Debug)]
pub struct HostObject {
    /// Object kind.
    pub kind: HostKind,
    data: RefCell<HostData>,
}

#[derive(Debug)]
enum HostData {
    Client(ClientState),
    Request(RequestState),
    Response(ResponseState),
    Pending(PendingJob),
}

/// HTTP work that `await` can finish later.
#[derive(Clone, Debug)]
pub enum PendingJob {
    /// One prepared request.
    One(PreparedRequest),
    /// A batch of prepared requests.
    Many(Vec<PreparedRequest>),
}

/// Request data that can leave the interpreter thread.
#[derive(Clone, Debug)]
pub struct PreparedRequest {
    /// HTTP method.
    pub method: String,
    /// Absolute URL.
    pub url: String,
    /// Headers copied from the client and the request.
    pub headers: Vec<(String, String)>,
    /// Optional body.
    pub body: Option<String>,
    /// Timeout in seconds.
    pub timeout_secs: u64,
}

/// Completed response data.
#[derive(Clone, Debug)]
pub struct FinishedResponse {
    /// Status code.
    pub status: u16,
    /// Final URL.
    pub url: String,
    /// Response headers.
    pub headers: Vec<(String, String)>,
    /// Response text.
    pub text: String,
}

#[derive(Debug)]
struct ClientState {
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
    body: Option<String>,
    timeout_secs: Option<u64>,
}

#[derive(Clone, Debug)]
struct ResponseState {
    status: u16,
    url: String,
    headers: Vec<(String, String)>,
    text: String,
}

/// Bound method on a native HTTP object.
#[derive(Clone, Debug)]
pub struct HostMethod {
    /// Receiver object.
    pub receiver: Rc<HostObject>,
    /// Method name.
    pub name: String,
}

/// Builds the `http` module.
#[must_use]
pub fn builtin_http() -> Value {
    let mut attrs = HashMap::new();
    attrs.insert(
        "Client".to_string(),
        Value::Builtin(crate::Builtin::HttpClient),
    );
    attrs.insert(
        "Request".to_string(),
        Value::Builtin(crate::Builtin::HttpRequest),
    );
    attrs.insert("get".to_string(), Value::Builtin(crate::Builtin::HttpGet));
    attrs.insert("post".to_string(), Value::Builtin(crate::Builtin::HttpPost));
    attrs.insert(
        "encode".to_string(),
        Value::Builtin(crate::Builtin::HttpEncode),
    );
    attrs.insert(
        "decode".to_string(),
        Value::Builtin(crate::Builtin::HttpDecode),
    );
    attrs.insert(
        "HttpError".to_string(),
        Value::Builtin(crate::Builtin::Exc("HttpError")),
    );
    attrs.insert(
        "serve".to_string(),
        Value::Builtin(crate::Builtin::HttpServe),
    );
    Value::Module {
        name: "http".to_string(),
        attrs: Rc::new(RefCell::new(attrs)),
    }
}

/// Creates an HTTP client.
pub fn make_client(args: &[Value], span: Span) -> Result<Value, Diagnostic> {
    if args.len() > 1 {
        return Err(arity("Client() takes at most one argument", span));
    }
    let base = match args.first() {
        None | Some(Value::None) => String::new(),
        Some(Value::Str(url)) => {
            check_base(url, span)?;
            url.to_string()
        }
        Some(other) => {
            return Err(type_error(
                format!(
                    "Client() base URL must be str, found `{}`",
                    other.type_name()
                ),
                span,
            ));
        }
    };
    Ok(host(
        HostKind::Client,
        HostData::Client(ClientState {
            base,
            headers: Vec::new(),
            timeout_secs: DEFAULT_TIMEOUT_SECS,
            agent: build_agent(DEFAULT_TIMEOUT_SECS),
        }),
    ))
}

/// Creates a request builder.
pub fn make_request(args: &[Value], span: Span) -> Result<Value, Diagnostic> {
    if args.len() != 2 {
        return Err(arity("Request() takes method and URL", span));
    }
    let method = expect_str(&args[0], "Request() method", span)?.to_ascii_uppercase();
    check_method(&method, span)?;
    let url = expect_str(&args[1], "Request() URL", span)?.to_string();
    Ok(new_request(method, url))
}

/// One-shot GET using a fresh client.
pub fn one_shot_get(args: &[Value], span: Span) -> Result<Value, Diagnostic> {
    let client = make_client(&[], span)?;
    call_client_method(&client_object(&client, span)?, "get", args, span, false)
}

/// One-shot POST using a fresh client.
pub fn one_shot_post(args: &[Value], span: Span) -> Result<Value, Diagnostic> {
    let client = make_client(&[], span)?;
    call_client_method(&client_object(&client, span)?, "post", args, span, false)
}

/// Encodes a value as JSON text.
pub fn encode_json(args: &[Value], span: Span) -> Result<Value, Diagnostic> {
    if args.len() != 1 {
        return Err(arity("encode() takes exactly one argument", span));
    }
    let json = value_to_json(&args[0], span)?;
    Ok(Value::Str(Rc::from(json.to_string())))
}

/// Decodes JSON text into a value.
pub fn decode_json(args: &[Value], span: Span) -> Result<Value, Diagnostic> {
    if args.len() != 1 {
        return Err(arity("decode() takes exactly one argument", span));
    }
    let text = expect_str(&args[0], "decode()", span)?;
    let json: JsonValue = serde_json::from_str(text)
        .map_err(|error| http_error(format!("invalid JSON: {error}"), span))?;
    json_to_value(&json, span)
}

/// Reads a field or method from a host object.
pub fn host_attr(object: &Rc<HostObject>, name: &str, span: Span) -> Result<Value, Diagnostic> {
    if let HostData::Response(response) = &*object.data.borrow() {
        match name {
            "status" => return Ok(Value::Int(i64::from(response.status))),
            "ok" => return Ok(Value::Bool((200..300).contains(&response.status))),
            "url" => return Ok(Value::Str(Rc::from(response.url.as_str()))),
            "text" => return Ok(Value::Str(Rc::from(response.text.as_str()))),
            "headers" => return Ok(headers_dict(&response.headers)),
            _ => {}
        }
    }
    if method_allowed(object.kind, name) {
        return Ok(Value::HostMethod(HostMethod {
            receiver: Rc::clone(object),
            name: name.to_string(),
        }));
    }
    Err(type_error(
        format!(
            "`{}` object has no attribute `{name}`",
            object.kind.type_name()
        ),
        span,
    ))
}

/// Calls a method on a host object.
pub fn call_host_method(
    method: &HostMethod,
    args: &[Value],
    span: Span,
    defer: bool,
) -> Result<Value, Diagnostic> {
    match method.receiver.kind {
        HostKind::Client => call_client_method(&method.receiver, &method.name, args, span, defer),
        HostKind::Request => call_request_method(&method.receiver, &method.name, args, span),
        HostKind::Response => call_response_method(&method.receiver, &method.name, args, span),
        HostKind::Pending => Err(type_error("pending HTTP work has no methods", span)),
    }
}

fn call_client_method(
    object: &Rc<HostObject>,
    name: &str,
    args: &[Value],
    span: Span,
    defer: bool,
) -> Result<Value, Diagnostic> {
    match name {
        "header" => {
            expect_len(name, args, 2, span)?;
            let key = expect_str(&args[0], "header()", span)?.to_string();
            let value = expect_str(&args[1], "header()", span)?.to_string();
            if let HostData::Client(client) = &mut *object.data.borrow_mut() {
                set_header(&mut client.headers, key, value);
            }
            Ok(Value::None)
        }
        "timeout" => {
            expect_len(name, args, 1, span)?;
            let seconds = expect_timeout(&args[0], span)?;
            if let HostData::Client(client) = &mut *object.data.borrow_mut() {
                client.timeout_secs = seconds;
                client.agent = build_agent(seconds);
            }
            Ok(Value::None)
        }
        "get" | "delete" | "head" => {
            if args.is_empty() || args.len() > 2 {
                return Err(arity(
                    format!("{name}() takes a URL and optional query"),
                    span,
                ));
            }
            let mut request = request_from_args(name, args, span)?;
            if let Some(query) = args.get(1) {
                request.query = query_pairs(query, span)?;
            }
            finish_or_defer(object, &request, span, defer)
        }
        "post" | "put" | "patch" => {
            if args.is_empty() || args.len() > 2 {
                return Err(arity(
                    format!("{name}() takes a URL and optional body"),
                    span,
                ));
            }
            let mut request = request_from_args(name, args, span)?;
            if let Some(body) = args.get(1) {
                apply_body(&mut request, body, span)?;
            }
            finish_or_defer(object, &request, span, defer)
        }
        "request" => {
            if args.len() != 2 {
                return Err(arity("request() takes method and URL", span));
            }
            make_request(args, span)
        }
        "send" => {
            expect_len(name, args, 1, span)?;
            let Value::Host(request) = &args[0] else {
                return Err(type_error("send() expected a Request", span));
            };
            if request.kind != HostKind::Request {
                return Err(type_error("send() expected a Request", span));
            }
            let state = match &*request.data.borrow() {
                HostData::Request(state) => state.clone(),
                _ => return Err(type_error("send() expected a Request", span)),
            };
            finish_or_defer(object, &state, span, defer)
        }
        "all" => {
            expect_len(name, args, 1, span)?;
            let requests = prepare_all(object, &args[0], span)?;
            if defer {
                return Ok(pending(PendingJob::Many(requests)));
            }
            let responses = run_batch(requests, span)?;
            Ok(Value::List(Rc::new(RefCell::new(responses))))
        }
        _ => Err(type_error(format!("unknown method `{name}`"), span)),
    }
}

fn call_request_method(
    object: &Rc<HostObject>,
    name: &str,
    args: &[Value],
    span: Span,
) -> Result<Value, Diagnostic> {
    let HostData::Request(request) = &mut *object.data.borrow_mut() else {
        return Err(type_error("expected a Request", span));
    };
    match name {
        "query" => {
            expect_len(name, args, 2, span)?;
            let key = expect_str(&args[0], "query()", span)?.to_string();
            let value = scalar_text(&args[1], span)?;
            request.query.push((key, value));
            Ok(Value::Host(Rc::clone(object)))
        }
        "header" => {
            expect_len(name, args, 2, span)?;
            let key = expect_str(&args[0], "header()", span)?.to_string();
            let value = expect_str(&args[1], "header()", span)?.to_string();
            set_header(&mut request.headers, key, value);
            Ok(Value::Host(Rc::clone(object)))
        }
        "body" => {
            expect_len(name, args, 1, span)?;
            request.body = Some(expect_str(&args[0], "body()", span)?.to_string());
            Ok(Value::Host(Rc::clone(object)))
        }
        "json" => {
            expect_len(name, args, 1, span)?;
            let encoded = value_to_json(&args[0], span)?.to_string();
            request.body = Some(encoded);
            set_header(
                &mut request.headers,
                "Content-Type".to_string(),
                "application/json".to_string(),
            );
            Ok(Value::Host(Rc::clone(object)))
        }
        "timeout" => {
            expect_len(name, args, 1, span)?;
            request.timeout_secs = Some(expect_timeout(&args[0], span)?);
            Ok(Value::Host(Rc::clone(object)))
        }
        _ => Err(type_error(format!("unknown method `{name}`"), span)),
    }
}

fn call_response_method(
    object: &Rc<HostObject>,
    name: &str,
    args: &[Value],
    span: Span,
) -> Result<Value, Diagnostic> {
    let HostData::Response(response) = &*object.data.borrow() else {
        return Err(type_error("expected a Response", span));
    };
    match name {
        "json" => {
            expect_len(name, args, 0, span)?;
            let json: JsonValue = serde_json::from_str(&response.text)
                .map_err(|error| http_error(format!("response is not JSON: {error}"), span))?;
            json_to_value(&json, span)
        }
        "header" => {
            expect_len(name, args, 1, span)?;
            let key = expect_str(&args[0], "header()", span)?;
            let found = response
                .headers
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(key))
                .map(|(_, value)| Value::Str(Rc::from(value.as_str())));
            Ok(found.unwrap_or(Value::None))
        }
        "raise_for_status" => {
            expect_len(name, args, 0, span)?;
            if (200..300).contains(&response.status) {
                Ok(Value::Host(Rc::clone(object)))
            } else {
                Err(http_error(format!("HTTP {}", response.status), span))
            }
        }
        _ => Err(type_error(format!("unknown method `{name}`"), span)),
    }
}

fn send_with_client(
    object: &Rc<HostObject>,
    request: &RequestState,
    span: Span,
) -> Result<Value, Diagnostic> {
    let HostData::Client(client) = &*object.data.borrow() else {
        return Err(type_error("expected a Client", span));
    };
    let response = execute(client, request, span)?;
    Ok(host(HostKind::Response, HostData::Response(response)))
}

fn execute(
    client: &ClientState,
    request: &RequestState,
    span: Span,
) -> Result<ResponseState, Diagnostic> {
    let url = resolve_url(&client.base, &request.url, span)?;
    let url = append_query(&url, &request.query);
    let timeout = request.timeout_secs.unwrap_or(client.timeout_secs);
    let agent = if timeout == client.timeout_secs {
        client.agent.clone()
    } else {
        build_agent(timeout)
    };

    let headers: Vec<(String, String)> = client
        .headers
        .iter()
        .chain(request.headers.iter())
        .cloned()
        .collect();
    let mut response = dispatch(
        &agent,
        &request.method,
        &url,
        &headers,
        request.body.as_deref(),
        span,
    )?;

    let status = response.status().as_u16();
    let final_url = response.get_uri().to_string();
    let mut response_headers = Vec::new();
    for (name, value) in response.headers() {
        if let Ok(text) = value.to_str() {
            response_headers.push((name.as_str().to_string(), text.to_string()));
        }
    }
    let text = response
        .body_mut()
        .with_config()
        .limit(MAX_BODY_BYTES as u64)
        .read_to_string()
        .map_err(|error| http_error(error.to_string(), span))?;
    let headers = response_headers;
    Ok(ResponseState {
        status,
        url: final_url,
        headers,
        text,
    })
}

fn dispatch(
    agent: &Agent,
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: Option<&str>,
    span: Span,
) -> Result<ureq::http::Response<ureq::Body>, Diagnostic> {
    let map_err = |error: ureq::Error| http_error(error.to_string(), span);
    match method {
        "GET" => {
            let mut builder = agent.get(url);
            for (name, value) in headers {
                builder = builder.header(name, value);
            }
            builder.call().map_err(map_err)
        }
        "HEAD" => {
            let mut builder = agent.head(url);
            for (name, value) in headers {
                builder = builder.header(name, value);
            }
            builder.call().map_err(map_err)
        }
        "DELETE" => {
            let mut builder = agent.delete(url);
            for (name, value) in headers {
                builder = builder.header(name, value);
            }
            if let Some(body) = body {
                builder.force_send_body().send(body).map_err(map_err)
            } else {
                builder.call().map_err(map_err)
            }
        }
        "POST" | "PUT" | "PATCH" => {
            let mut builder = match method {
                "PUT" => agent.put(url),
                "PATCH" => agent.patch(url),
                _ => agent.post(url),
            };
            for (name, value) in headers {
                builder = builder.header(name, value);
            }
            builder.send(body.unwrap_or("")).map_err(map_err)
        }
        _ => Err(http_error(
            format!("unsupported HTTP method `{method}`"),
            span,
        )),
    }
}

fn build_agent(timeout_secs: u64) -> Agent {
    Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(timeout_secs)))
        .user_agent("RslPython/0.1")
        .max_redirects(8)
        .build()
        .into()
}

fn new_request(method: String, url: String) -> Value {
    host(
        HostKind::Request,
        HostData::Request(RequestState {
            method,
            url,
            query: Vec::new(),
            headers: Vec::new(),
            body: Option::None,
            timeout_secs: Option::None,
        }),
    )
}

fn request_from_args(method: &str, args: &[Value], span: Span) -> Result<RequestState, Diagnostic> {
    let url = expect_str(&args[0], "URL", span)?.to_string();
    Ok(RequestState {
        method: method.to_ascii_uppercase(),
        url,
        query: Vec::new(),
        headers: Vec::new(),
        body: Option::None,
        timeout_secs: Option::None,
    })
}

fn apply_body(request: &mut RequestState, body: &Value, span: Span) -> Result<(), Diagnostic> {
    match body {
        Value::Str(text) => {
            request.body = Some(text.to_string());
        }
        Value::Dict(_) | Value::List(_) => {
            request.body = Some(value_to_json(body, span)?.to_string());
            set_header(
                &mut request.headers,
                "Content-Type".to_string(),
                "application/json".to_string(),
            );
        }
        other => {
            return Err(type_error(
                format!(
                    "request body must be str, dict, or list, found `{}`",
                    other.type_name()
                ),
                span,
            ));
        }
    }
    Ok(())
}

fn resolve_url(base: &str, url: &str, span: Span) -> Result<String, Diagnostic> {
    if url.starts_with("http://") || url.starts_with("https://") {
        return Ok(url.to_string());
    }
    if url.contains("://") {
        return Err(http_error("only http and https URLs are allowed", span));
    }
    if base.is_empty() {
        return Err(http_error("relative URL needs a Client base URL", span));
    }
    let joined = if base.ends_with('/') && url.starts_with('/') {
        format!("{}{}", base.trim_end_matches('/'), url)
    } else if base.ends_with('/') || url.starts_with('/') {
        format!("{base}{url}")
    } else {
        format!("{base}/{url}")
    };
    if joined.starts_with("http://") || joined.starts_with("https://") {
        Ok(joined)
    } else {
        Err(http_error("only http and https URLs are allowed", span))
    }
}

fn append_query(url: &str, query: &[(String, String)]) -> String {
    if query.is_empty() {
        return url.to_string();
    }
    let encoded = query
        .iter()
        .map(|(key, value)| format!("{}={}", percent_encode(key), percent_encode(value)))
        .collect::<Vec<_>>()
        .join("&");
    if url.contains('?') {
        format!("{url}&{encoded}")
    } else {
        format!("{url}?{encoded}")
    }
}

fn percent_encode(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(char::from(byte));
            }
            _ => {
                let _ = write!(out, "%{byte:02X}");
            }
        }
    }
    out
}

fn query_pairs(value: &Value, span: Span) -> Result<Vec<(String, String)>, Diagnostic> {
    let Value::Dict(items) = value else {
        return Err(type_error("query must be a dict", span));
    };
    let mut pairs = Vec::new();
    for (key, item) in items.borrow().iter() {
        let Value::Str(name) = key else {
            return Err(type_error("query keys must be strings", span));
        };
        pairs.push((name.to_string(), scalar_text(item, span)?));
    }
    Ok(pairs)
}

fn value_to_json(value: &Value, span: Span) -> Result<JsonValue, Diagnostic> {
    Ok(match value {
        Value::None => JsonValue::Null,
        Value::Bool(flag) => JsonValue::Bool(*flag),
        Value::Int(number) => JsonValue::Number(Number::from(*number)),
        Value::Float(number) => Number::from_f64(*number)
            .map(JsonValue::Number)
            .ok_or_else(|| type_error("cannot encode non-finite float as JSON", span))?,
        Value::Str(text) => JsonValue::String(text.to_string()),
        Value::List(items) => {
            let mut out = Vec::new();
            for item in items.borrow().iter() {
                out.push(value_to_json(item, span)?);
            }
            JsonValue::Array(out)
        }
        Value::Dict(items) => {
            let mut out = Map::new();
            for (key, item) in items.borrow().iter() {
                let Value::Str(name) = key else {
                    return Err(type_error("JSON object keys must be strings", span));
                };
                out.insert(name.to_string(), value_to_json(item, span)?);
            }
            JsonValue::Object(out)
        }
        other => {
            return Err(type_error(
                format!("cannot encode `{}` as JSON", other.type_name()),
                span,
            ));
        }
    })
}

fn json_to_value(value: &JsonValue, span: Span) -> Result<Value, Diagnostic> {
    Ok(match value {
        JsonValue::Null => Value::None,
        JsonValue::Bool(flag) => Value::Bool(*flag),
        JsonValue::Number(number) => {
            if let Some(int) = number.as_i64() {
                Value::Int(int)
            } else if let Some(float) = number.as_f64() {
                Value::Float(float)
            } else {
                return Err(http_error("JSON number is out of range", span));
            }
        }
        JsonValue::String(text) => Value::Str(Rc::from(text.as_str())),
        JsonValue::Array(items) => {
            let mut out = Vec::new();
            for item in items {
                out.push(json_to_value(item, span)?);
            }
            Value::List(Rc::new(RefCell::new(out)))
        }
        JsonValue::Object(items) => {
            let mut out = Vec::new();
            for (key, item) in items {
                out.push((
                    Value::Str(Rc::from(key.as_str())),
                    json_to_value(item, span)?,
                ));
            }
            Value::Dict(Rc::new(RefCell::new(out)))
        }
    })
}

fn headers_dict(headers: &[(String, String)]) -> Value {
    let items = headers
        .iter()
        .map(|(name, value)| {
            (
                Value::Str(Rc::from(name.as_str())),
                Value::Str(Rc::from(value.as_str())),
            )
        })
        .collect();
    Value::Dict(Rc::new(RefCell::new(items)))
}

fn method_allowed(kind: HostKind, name: &str) -> bool {
    match kind {
        HostKind::Client => matches!(
            name,
            "header"
                | "timeout"
                | "get"
                | "post"
                | "put"
                | "patch"
                | "delete"
                | "head"
                | "request"
                | "send"
                | "all"
        ),
        HostKind::Pending => false,
        HostKind::Request => matches!(name, "query" | "header" | "body" | "json" | "timeout"),
        HostKind::Response => matches!(name, "json" | "header" | "raise_for_status"),
    }
}

fn host(kind: HostKind, data: HostData) -> Value {
    Value::Host(Rc::new(HostObject {
        kind,
        data: RefCell::new(data),
    }))
}

fn client_object(value: &Value, span: Span) -> Result<Rc<HostObject>, Diagnostic> {
    match value {
        Value::Host(object) if object.kind == HostKind::Client => Ok(Rc::clone(object)),
        _ => Err(type_error("expected a Client", span)),
    }
}

fn set_header(headers: &mut Vec<(String, String)>, name: String, value: String) {
    if let Some((_, existing)) = headers
        .iter_mut()
        .find(|(key, _)| key.eq_ignore_ascii_case(&name))
    {
        *existing = value;
    } else {
        headers.push((name, value));
    }
}

fn check_base(url: &str, span: Span) -> Result<(), Diagnostic> {
    if url.starts_with("http://") || url.starts_with("https://") {
        Ok(())
    } else {
        Err(http_error(
            "Client base URL must start with http:// or https://",
            span,
        ))
    }
}

fn check_method(method: &str, span: Span) -> Result<(), Diagnostic> {
    if matches!(method, "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD") {
        Ok(())
    } else {
        Err(http_error(
            format!("unsupported HTTP method `{method}`"),
            span,
        ))
    }
}

fn expect_timeout(value: &Value, span: Span) -> Result<u64, Diagnostic> {
    match value {
        Value::Int(seconds) if *seconds > 0 => Ok(*seconds as u64),
        _ => Err(type_error("timeout must be a positive int", span)),
    }
}

fn scalar_text(value: &Value, span: Span) -> Result<String, Diagnostic> {
    match value {
        Value::Str(text) => Ok(text.to_string()),
        Value::Int(number) => Ok(number.to_string()),
        Value::Float(number) => Ok(number.to_string()),
        Value::Bool(true) => Ok("True".to_string()),
        Value::Bool(false) => Ok("False".to_string()),
        other => Err(type_error(
            format!("expected a scalar value, found `{}`", other.type_name()),
            span,
        )),
    }
}

fn expect_str<'a>(value: &'a Value, what: &str, span: Span) -> Result<&'a str, Diagnostic> {
    match value {
        Value::Str(text) => Ok(text),
        other => Err(type_error(
            format!("{what} must be str, found `{}`", other.type_name()),
            span,
        )),
    }
}

fn expect_len(name: &str, args: &[Value], expected: usize, span: Span) -> Result<(), Diagnostic> {
    if args.len() == expected {
        Ok(())
    } else {
        Err(arity(
            format!("{name}() takes exactly {expected} arguments"),
            span,
        ))
    }
}

fn arity(message: impl Into<String>, span: Span) -> Diagnostic {
    Diagnostic::error(ErrorCode::ArityMismatch, message, span)
}

fn type_error(message: impl Into<String>, span: Span) -> Diagnostic {
    Diagnostic::error(ErrorCode::TypeError, message, span)
}

fn http_error(message: impl Into<String>, span: Span) -> Diagnostic {
    Diagnostic::error(ErrorCode::HttpError, message, span)
}

fn finish_or_defer(
    object: &Rc<HostObject>,
    request: &RequestState,
    span: Span,
    defer: bool,
) -> Result<Value, Diagnostic> {
    if defer {
        return Ok(pending(PendingJob::One(prepare(object, request, span)?)));
    }
    send_with_client(object, request, span)
}

fn pending(job: PendingJob) -> Value {
    host(HostKind::Pending, HostData::Pending(job))
}

/// Takes pending HTTP work out of a value.
pub fn take_pending(value: &Value) -> Option<PendingJob> {
    let Value::Host(object) = value else {
        return Option::None;
    };
    if object.kind != HostKind::Pending {
        return Option::None;
    }
    match &*object.data.borrow() {
        HostData::Pending(job) => Some(job.clone()),
        _ => Option::None,
    }
}

fn prepare(
    object: &Rc<HostObject>,
    request: &RequestState,
    span: Span,
) -> Result<PreparedRequest, Diagnostic> {
    let HostData::Client(client) = &*object.data.borrow() else {
        return Err(type_error("expected a Client", span));
    };
    let url = resolve_url(&client.base, &request.url, span)?;
    let url = append_query(&url, &request.query);
    let timeout_secs = request.timeout_secs.unwrap_or(client.timeout_secs);
    let headers = client
        .headers
        .iter()
        .chain(request.headers.iter())
        .cloned()
        .collect();
    Ok(PreparedRequest {
        method: request.method.clone(),
        url,
        headers,
        body: request.body.clone(),
        timeout_secs,
    })
}

fn prepare_all(
    object: &Rc<HostObject>,
    urls: &Value,
    span: Span,
) -> Result<Vec<PreparedRequest>, Diagnostic> {
    let Value::List(items) = urls else {
        return Err(type_error("all() expected a list of URLs", span));
    };
    items
        .borrow()
        .iter()
        .map(|item| {
            let url = expect_str(item, "all()", span)?.to_string();
            let request = RequestState {
                method: "GET".to_string(),
                url,
                query: Vec::new(),
                headers: Vec::new(),
                body: Option::None,
                timeout_secs: Option::None,
            };
            prepare(object, &request, span)
        })
        .collect()
}

/// Runs one prepared request on the process HTTP pool.
pub fn execute_prepared(request: &PreparedRequest) -> Result<FinishedResponse, String> {
    pool_submit(request.clone())
}

/// Runs a batch through the capped HTTP pool and keeps input order.
pub fn run_batch(requests: Vec<PreparedRequest>, span: Span) -> Result<Vec<Value>, Diagnostic> {
    let mut replies = Vec::new();
    for request in requests {
        replies.push(pool_enqueue(request));
    }
    let mut responses = Vec::new();
    for reply in replies {
        let finished = reply
            .recv()
            .map_err(|_| http_error("HTTP pool stopped", span))?
            .map_err(|message| http_error(message, span))?;
        responses.push(response_value(finished));
    }
    Ok(responses)
}

/// Builds a response object from finished bytes.
#[must_use]
pub fn response_value(response: FinishedResponse) -> Value {
    host(
        HostKind::Response,
        HostData::Response(ResponseState {
            status: response.status,
            url: response.url,
            headers: response.headers,
            text: response.text,
        }),
    )
}

/// Runs a prepared batch and returns finished responses.
pub fn execute_prepared_batch(
    requests: Vec<PreparedRequest>,
) -> Result<Vec<FinishedResponse>, String> {
    let mut replies = Vec::new();
    for request in requests {
        replies.push(pool_enqueue(request));
    }
    let mut responses = Vec::new();
    for reply in replies {
        responses.push(
            reply
                .recv()
                .map_err(|_| "HTTP pool stopped".to_string())??,
        );
    }
    Ok(responses)
}

/// Completes pending work on the current thread.
pub fn finish_pending(job: PendingJob, span: Span) -> Result<Value, Diagnostic> {
    match job {
        PendingJob::One(request) => {
            let finished =
                execute_prepared(&request).map_err(|message| http_error(message, span))?;
            Ok(response_value(finished))
        }
        PendingJob::Many(requests) => {
            let responses = run_batch(requests, span)?;
            Ok(Value::List(Rc::new(RefCell::new(responses))))
        }
    }
}

struct PoolJob {
    request: PreparedRequest,
    reply: std::sync::mpsc::Sender<Result<FinishedResponse, String>>,
}

struct Pool {
    sender: std::sync::mpsc::Sender<PoolJob>,
    receiver: std::sync::Arc<std::sync::Mutex<std::sync::mpsc::Receiver<PoolJob>>>,
    threads: std::sync::atomic::AtomicUsize,
    busy: std::sync::atomic::AtomicUsize,
    queued: std::sync::atomic::AtomicUsize,
    cap: usize,
}

fn pool() -> &'static Pool {
    static POOL: std::sync::OnceLock<Pool> = std::sync::OnceLock::new();
    POOL.get_or_init(|| {
        let (sender, receiver) = std::sync::mpsc::channel();
        Pool {
            sender,
            receiver: std::sync::Arc::new(std::sync::Mutex::new(receiver)),
            threads: std::sync::atomic::AtomicUsize::new(0),
            busy: std::sync::atomic::AtomicUsize::new(0),
            queued: std::sync::atomic::AtomicUsize::new(0),
            cap: pool_cap(),
        }
    })
}

fn pool_cap() -> usize {
    std::env::var("RSLPYTHON_HTTP_POOL")
        .ok()
        .and_then(|value| value.parse().ok())
        .filter(|value| *value > 0)
        .unwrap_or(8)
}

fn pool_enqueue(
    request: PreparedRequest,
) -> std::sync::mpsc::Receiver<Result<FinishedResponse, String>> {
    let pool = pool();
    let (reply, receiver) = std::sync::mpsc::channel();
    pool.queued
        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let _ = pool.sender.send(PoolJob { request, reply });
    maybe_grow(pool);
    receiver
}

fn pool_submit(request: PreparedRequest) -> Result<FinishedResponse, String> {
    pool_enqueue(request)
        .recv()
        .map_err(|_| "HTTP pool stopped".to_string())?
}

fn maybe_grow(pool: &Pool) {
    let threads = pool.threads.load(std::sync::atomic::Ordering::SeqCst);
    let busy = pool.busy.load(std::sync::atomic::Ordering::SeqCst);
    let queued = pool.queued.load(std::sync::atomic::Ordering::SeqCst);
    if threads == 0 || (queued > 0 && busy >= threads && threads < pool.cap) {
        pool.threads
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let receiver = std::sync::Arc::clone(&pool.receiver);
        std::thread::spawn(move || pool_worker(&receiver));
    }
}

fn pool_worker(receiver: &std::sync::Mutex<std::sync::mpsc::Receiver<PoolJob>>) {
    let pool = pool();
    loop {
        let job = {
            let Ok(guard) = receiver.lock() else {
                return;
            };
            guard.recv()
        };
        let Ok(job) = job else {
            return;
        };
        pool.queued
            .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        pool.busy.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        maybe_grow(pool);
        let result = execute_raw(&job.request);
        let _ = job.reply.send(result);
        pool.busy.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

fn execute_raw(request: &PreparedRequest) -> Result<FinishedResponse, String> {
    let agent = build_agent(request.timeout_secs);
    let span = Span::point(0);
    let mut response = dispatch(
        &agent,
        &request.method,
        &request.url,
        &request.headers,
        request.body.as_deref(),
        span,
    )
    .map_err(|diagnostic| diagnostic.message)?;
    let status = response.status().as_u16();
    let url = response.get_uri().to_string();
    let mut headers = Vec::new();
    for (name, value) in response.headers() {
        if let Ok(text) = value.to_str() {
            headers.push((name.as_str().to_string(), text.to_string()));
        }
    }
    let text = response
        .body_mut()
        .with_config()
        .limit(MAX_BODY_BYTES as u64)
        .read_to_string()
        .map_err(|error| error.to_string())?;
    Ok(FinishedResponse {
        status,
        url,
        headers,
        text,
    })
}
