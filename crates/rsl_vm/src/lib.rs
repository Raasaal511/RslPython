//! Register virtual machine, builtins, and native modules for `RslPython`.

use std::path::PathBuf;
use std::sync::Arc;
use std::thread;

use rsl_compiler::{Mode, compile_source_in};
use rsl_diagnostics::{DiagnosticBag, SourceFile};
use rsl_types::TypeEnv;

mod builtins;
mod bytes;
mod crypto;
mod datetime;
mod dict;
mod error;
mod files;
mod format;
mod http;
mod interp;
mod json;
mod logging;
mod methods;
mod modules;
mod number;
mod ops;
mod percent;
mod postgres;
mod quick;
mod random;
mod regex;
mod serve;
mod sewn;
mod shape;
mod step;
mod stop;
mod stream;
mod system;
mod task;
mod testing;
mod unboxed;
mod value;
mod wire;

use interp::Vm;
use modules::Output;
pub use modules::is_builtin;
pub use system::set_arguments;
pub use testing::{FileResult, TestResult};

/// Stack size of the thread that should run programs.
///
/// Deeply nested data is copied, compared, and dropped recursively.
pub const STACK_SIZE: usize = 256 * 1024 * 1024;

/// VM execution result.
#[derive(Clone, Debug)]
pub struct RunOutput {
    /// Captured standard output. Empty for a streaming session.
    pub stdout: String,
    /// Runtime or compile diagnostics.
    pub diagnostics: DiagnosticBag,
    /// File that the diagnostics point into.
    pub source: Arc<SourceFile>,
    /// Exit code of the process, when the program ended with `SystemExit`.
    pub exit: Option<i32>,
}

/// Compiles and runs source, capturing its output.
#[must_use]
pub fn run_source(source: &str) -> RunOutput {
    let run = || {
        let mut session = Session::new();
        if let Ok(cwd) = std::env::current_dir() {
            session.add_search_path(cwd);
        }
        session.run(source)
    };
    thread::scope(|scope| {
        thread::Builder::new()
            .stack_size(STACK_SIZE)
            .spawn_scoped(scope, run)
            .ok()
            .and_then(|handle| handle.join().ok())
            .unwrap_or_else(|| panic!("interpreter thread failed"))
    })
}

/// Persistent interpreter session used by the REPL and file execution.
pub struct Session {
    vm: Vm,
    env: TypeEnv,
    namespace: usize,
}

impl Session {
    /// Creates a session that captures output.
    #[must_use]
    pub fn new() -> Self {
        Self::with_output(Output::Capture(String::new()))
    }

    /// Creates a session that prints directly to standard output.
    #[must_use]
    pub fn streaming() -> Self {
        Self::with_output(Output::stdout())
    }

    fn with_output(output: Output) -> Self {
        let mut vm = Vm::new(output);
        let namespace = vm.add_namespace("__main__", "");
        let mut session = Self {
            vm,
            env: TypeEnv::default(),
            namespace,
        };
        if let Ok(paths) = std::env::var("RSLPYTHONPATH") {
            for path in std::env::split_paths(&paths) {
                session.add_search_path(path);
            }
        }
        session
    }

    /// Adds a directory used to resolve `import`.
    pub fn add_search_path(&mut self, path: impl Into<PathBuf>) {
        self.vm.search_paths.push(path.into());
    }

    /// Runs a program. Names from earlier runs stay visible.
    pub fn run(&mut self, source: &str) -> RunOutput {
        self.run_as("<string>", source, Mode::Script)
    }

    /// Runs a program file.
    pub fn run_file(&mut self, name: &str, source: &str) -> RunOutput {
        self.run_as(name, source, Mode::Script)
    }

    /// Runs one REPL input and prints the value of an expression.
    pub fn run_interactive(&mut self, source: &str) -> RunOutput {
        self.run_as("<stdin>", source, Mode::Interactive)
    }

    fn run_as(&mut self, name: &str, source: &str, mode: Mode) -> RunOutput {
        let mut source = Arc::new(SourceFile::new(name, source));
        let TypeEnv { project, file, .. } = self.vm.type_env("", name);
        (self.env.project, self.env.file) = (project, file);
        let compiled = compile_source_in(&source, &self.env, mode);
        let mut diagnostics = compiled.diagnostics;
        let mut exit = None;
        if let Some(chunk) = compiled.module {
            // Names bound before an error stay defined, so their types must stay known too.
            self.env = compiled.env;
            if let Err(raised) = self.vm.run_module(&chunk, self.namespace) {
                if let Some(ended) = self.vm.system_exit(&raised) {
                    exit = Some(ended);
                } else {
                    let text = self.vm.describe_raise(&raised);
                    let (diagnostic, origin) = raised.into_diagnostic(text);
                    diagnostics.push(diagnostic);
                    source = origin.unwrap_or(source);
                }
            }
        }
        self.vm.output.flush();
        stream::flush_all();
        // The message comes after the printed output, as on a terminal.
        if let Some(message) = exit.as_mut().and_then(|ended| ended.message.take()) {
            eprintln!("{message}");
        }
        let stdout = match &mut self.vm.output {
            Output::Capture(text) => std::mem::take(text),
            Output::Stdout(..) => String::new(),
        };
        RunOutput {
            stdout,
            diagnostics,
            source,
            exit: exit.map(|ended| ended.code),
        }
    }
}

impl Default for Session {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_annotated_add() {
        let source = "def add(a: int, b: int) -> int:\n    return a + b\nprint(add(2, 3))\n";
        let output = run_source(source);
        assert!(output.diagnostics.diagnostics().is_empty());
        assert_eq!(output.stdout, "5\n");
    }

    #[test]
    fn rejects_runtime_annotation_mismatch() {
        let source = "n: int = 1\nn = \"hi\"\n";
        let output = run_source(source);
        assert!(output.diagnostics.has_errors() || output.stdout.is_empty());
        // static checker should already catch this
        assert!(output.diagnostics.has_errors());
    }

    #[test]
    fn rejects_dynamic_value_assigned_to_typed_local() {
        let source = "def f():\n    n: int = 1\n    x = \"hi\"\n    n = x\n    print(n)\nf()\n";
        let output = run_source(source);
        assert!(output.diagnostics.has_errors());
        assert_eq!(output.stdout, "");
    }

    #[test]
    fn session_keeps_typed_globals() {
        let mut session = Session::new();
        let first = session.run("n: int = 1\n");
        assert!(first.diagnostics.diagnostics().is_empty());
        let second = session.run("n = \"hi\"\n");
        assert!(second.diagnostics.has_errors());
    }

    /// Reads a whole request. Windows resets a connection that closes with unread data.
    fn read_request(stream: &mut std::net::TcpStream) -> String {
        use std::io::{BufRead, BufReader, Read};
        let mut reader = BufReader::new(stream);
        let mut head = String::new();
        while !head.ends_with("\r\n\r\n") && reader.read_line(&mut head).is_ok_and(|read| read > 0)
        {
        }
        let length = head
            .lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
            .and_then(|(_, value)| value.trim().parse().ok())
            .unwrap_or(0);
        let mut body = vec![0; length];
        let _ = reader.read_exact(&mut body);
        head
    }

    #[test]
    fn http_client_talks_to_local_api() {
        use std::io::Write;
        use std::net::TcpListener;
        use std::thread;

        let listener = TcpListener::bind("127.0.0.1:0")
            .unwrap_or_else(|error| panic!("bind local api: {error}"));
        let port = listener
            .local_addr()
            .unwrap_or_else(|error| panic!("local addr: {error}"))
            .port();
        thread::spawn(move || {
            for _ in 0..2 {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                read_request(&mut stream);
                let body = "{\"name\":\"Ada\",\"ok\":true}";
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes());
            }
        });

        let source = format!(
            "import http\n\
             client = http.Client(\"http://127.0.0.1:{port}\")\n\
             client.header(\"Accept\", \"application/json\")\n\
             res = client.get(\"/users\", {{\"q\": \"ada\"}})\n\
             print(res.status)\n\
             print(res.ok)\n\
             data = res.json()\n\
             print(data[\"name\"])\n\
             posted = client.post(\"/users\", {{\"name\": \"Ada\"}})\n\
             print(posted.json()[\"ok\"])\n"
        );
        let output = run_source(&source);
        assert!(
            output.diagnostics.diagnostics().is_empty(),
            "{:?}",
            output.diagnostics.diagnostics()
        );
        assert_eq!(output.stdout, "200\nTrue\nAda\nTrue\n");
    }

    #[test]
    fn task_map_copies_and_keeps_order() {
        let source = "import task\ndef work(n):\n    xs = [n]\n    xs.append(n)\n    return xs\nitems = [1, 2, 3]\nprint(task.map(work, items))\nprint(items)\n";
        let output = run_source(source);
        assert!(
            output.diagnostics.diagnostics().is_empty(),
            "{:?}",
            output.diagnostics.diagnostics()
        );
        assert_eq!(output.stdout, "[[1, 1], [2, 2], [3, 3]]\n[1, 2, 3]\n");
    }

    #[test]
    fn task_rejects_class_instance() {
        let source = "import task\nclass Box:\n    def __init__(self):\n        self.n = 1\ndef work(box):\n    return 1\nprint(task.run(work, Box()))\n";
        let output = run_source(source);
        assert!(output.diagnostics.has_errors());
    }

    #[test]
    fn task_together_runs_functions() {
        let source = "import task\ndef left():\n    return 1\ndef right():\n    return 2\nprint(task.together(left, right))\nprint(task.run(left))\n";
        let output = run_source(source);
        assert!(
            output.diagnostics.diagnostics().is_empty(),
            "{:?}",
            output.diagnostics.diagnostics()
        );
        assert_eq!(output.stdout, "[1, 2]\n1\n");
    }

    #[test]
    fn await_outside_async_is_an_error() {
        let output = run_source("await 1\n");
        assert!(output.diagnostics.has_errors());
    }

    #[test]
    fn client_all_keeps_order() {
        use std::io::Write;
        use std::net::TcpListener;
        use std::thread;

        let listener = TcpListener::bind("127.0.0.1:0")
            .unwrap_or_else(|error| panic!("bind local api: {error}"));
        let port = listener
            .local_addr()
            .unwrap_or_else(|error| panic!("local addr: {error}"))
            .port();
        thread::spawn(move || {
            for _ in 0..3 {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let request = read_request(&mut stream);
                let body = if request.contains("/a") {
                    "A"
                } else if request.contains("/b") {
                    "B"
                } else {
                    "C"
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes());
            }
        });
        let source = format!(
            "import http\n\
             client = http.Client(\"http://127.0.0.1:{port}\")\n\
             pages = client.all([\"/a\", \"/b\", \"/c\"])\n\
             print(pages[0].text)\n\
             print(pages[1].text)\n\
             print(pages[2].text)\n"
        );
        let output = run_source(&source);
        assert!(
            output.diagnostics.diagnostics().is_empty(),
            "{:?}",
            output.diagnostics.diagnostics()
        );
        assert_eq!(output.stdout, "A\nB\nC\n");
    }

    /// Starts a server program on a free port and returns the port.
    pub fn start_server(program: impl FnOnce(u16) -> String) -> u16 {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|probe| probe.local_addr())
            .unwrap_or_else(|error| panic!("free port: {error}"))
            .port();
        let source = program(port);
        thread::spawn(move || {
            let output = run_source(&source);
            panic!("server stopped: {:?}", output.diagnostics.diagnostics());
        });
        for _ in 0..200 {
            if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
                return port;
            }
            thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("server did not start");
    }

    /// Sends the parts with pauses and returns the whole response.
    pub fn exchange(port: u16, parts: &[&str]) -> String {
        use std::io::{Read, Write};
        let mut stream = std::net::TcpStream::connect(("127.0.0.1", port))
            .unwrap_or_else(|error| panic!("connect: {error}"));
        for part in parts {
            let _ = stream.write_all(part.as_bytes());
            thread::sleep(std::time::Duration::from_millis(20));
        }
        let mut text = String::new();
        let _ = stream.read_to_string(&mut text);
        text
    }

    const ROUTES: &str = r#"
import http
import task
import time
import web

app = web.App()

def double(n):
    return n * 2

@app.get("/slow")
async def slow(req):
    await time.sleep(0.4)
    return "slow"

@app.get("/users/{id}")
async def user(req):
    return {"id": int(req["params"]["id"]), "q": req["query"].get("q")}

@app.post("/echo")
async def echo(req):
    return {"status": 201, "body": req["json"]}

@app.post("/bytes")
async def reverse(req):
    print(req["body"])
    return req["content"][::-1]

@app.get("/task")
async def run(req):
    return str(await task.run(double, 21))

@app.get("/upstream")
async def upstream(req):
    try:
        await http.get("http://127.0.0.1:1/")
    except http.HttpError:
        return {"status": 502, "body": "down"}

@app.get("/secret")
async def secret(req):
    return {}["password"]
"#;

    #[test]
    fn serves_requests() {
        let port = start_server(|port| format!("{ROUTES}\napp.run({port}, workers=1)\n"));
        let get = |path: &str| {
            exchange(
                port,
                &[&format!(
                    "GET {path} HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n"
                )],
            )
        };
        assert!(get("/users/7?q=a%20b").ends_with(r#"{"id":7,"q":"a b"}"#));
        assert!(get("/task").ends_with("42"));
        assert!(get("/upstream").starts_with("HTTP/1.1 502"));
        assert!(get("/nothing").starts_with("HTTP/1.1 404"));
        assert!(get("/echo").starts_with("HTTP/1.1 405"));
        let failed = get("/secret");
        assert!(failed.starts_with("HTTP/1.1 500"), "{failed}");
        assert!(!failed.contains("password"), "{failed}");
        // The body arrives after the headers.
        let head = "POST /echo HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\
                    Content-Type: application/json\r\nContent-Length: 7\r\n\r\n";
        let echoed = exchange(port, &[head, "{\"a\"", ":1}"]);
        assert!(echoed.ends_with(r#"{"a":1}"#), "{echoed}");
        let wrong = exchange(port, &[head, "{\"a\"", ":1 "]);
        assert!(wrong.starts_with("HTTP/1.1 400"), "{wrong}");
    }

    #[test]
    fn exchanges_bytes() {
        let port = start_server(|port| format!("{ROUTES}\napp.run({port}, workers=1)\n"));
        let source = format!(
            "import http\n\
             client = http.Client(\"http://127.0.0.1:{port}\")\n\
             res = client.post(\"/bytes\", b\"\\x00\\xff\\xfeA\")\n\
             print(res.content, res.header(\"content-type\"), len(res.text))\n\
             req = client.request(\"POST\", \"/bytes\").body(b\"\\xff\")\n\
             print(client.send(req).content)\n\
             print(client.post(\"/bytes\", \"abc\").text)\n"
        );
        let output = run_source(&source);
        assert!(!output.diagnostics.has_errors(), "{:?}", output.diagnostics);
        assert_eq!(
            output.stdout,
            "b'A\\xfe\\xff\\x00' application/octet-stream 4\nb'\\xff'\ncba\n"
        );
    }

    #[test]
    fn several_workers_share_a_port() {
        let port = start_server(|port| format!("{ROUTES}\napp.run({port}, workers=3)\n"));
        let clients: Vec<_> = (0..8)
            .map(|_| {
                thread::spawn(move || {
                    let request = "GET /users/5 HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n";
                    (0..5).all(|_| exchange(port, &[request]).contains("\"id\":5"))
                })
            })
            .collect();
        for client in clients {
            assert!(client.join().unwrap_or(false));
        }
    }

    #[test]
    fn waiting_requests_do_not_block_others() {
        let port = start_server(|port| format!("{ROUTES}\napp.run({port}, workers=1)\n"));
        let silent: Vec<_> = (0..20)
            .filter_map(|_| std::net::TcpStream::connect(("127.0.0.1", port)).ok())
            .collect();
        let request =
            |path: &str| format!("GET {path} HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n");
        let started = std::time::Instant::now();
        let slow: Vec<_> = (0..10)
            .map(|_| {
                let request = request("/slow");
                thread::spawn(move || exchange(port, &[&request]))
            })
            .collect();
        thread::sleep(std::time::Duration::from_millis(50));
        let fast = std::time::Instant::now();
        assert!(exchange(port, &[&request("/users/1")]).contains("\"id\":1"));
        assert!(fast.elapsed() < std::time::Duration::from_millis(250));
        for handle in slow {
            assert!(handle.join().is_ok_and(|text| text.ends_with("slow")));
        }
        // Ten waits of 0.4 seconds overlap on a single worker.
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        drop(silent);
    }
}
