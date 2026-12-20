//! Tests of a running server: logs and the way it stops.
//!
//! Signals exist only on Unix. On Windows the same code reacts to Ctrl-C.
#![cfg(unix)]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

struct Server {
    child: Child,
    port: u16,
}

impl Server {
    fn start(settings: &[(&str, &str)]) -> Self {
        let port = TcpListener::bind("127.0.0.1:0")
            .and_then(|probe| probe.local_addr())
            .unwrap_or_else(|error| panic!("free port: {error}"))
            .port();
        let program = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/service");
        let child = Command::new(env!("CARGO_BIN_EXE_rslpython"))
            .arg("main.rspy")
            .current_dir(program)
            .env_remove("LOG")
            .env("PORT", port.to_string())
            .envs(settings.iter().copied())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap_or_else(|error| panic!("run rslpython: {error}"));
        let server = Self { child, port };
        for _ in 0..500 {
            if TcpStream::connect(("127.0.0.1", port)).is_ok() {
                return server;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("server did not start");
    }

    /// Sends a request without waiting for the answer.
    fn send(&self, path: &str) -> TcpStream {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port))
            .unwrap_or_else(|error| panic!("connect: {error}"));
        write!(stream, "GET {path} HTTP/1.1\r\nHost: test\r\n\r\n")
            .unwrap_or_else(|error| panic!("send: {error}"));
        stream
    }

    /// Sends a request whose handler prints when it starts, and waits for that.
    fn begin(&mut self, path: &str) -> TcpStream {
        let stream = self.send(path);
        let mut started = [0; 8];
        if let Some(stdout) = &mut self.child.stdout {
            stdout
                .read_exact(&mut started)
                .unwrap_or_else(|error| panic!("the handler did not start: {error}"));
        }
        assert_eq!(&started, b"started\n");
        stream
    }

    fn signal(&self, name: &str) {
        let sent = Command::new("kill")
            .args([name, &self.child.id().to_string()])
            .status();
        assert!(sent.is_ok_and(|status| status.success()));
    }

    fn finish(self) -> (Output, String) {
        let output = self
            .child
            .wait_with_output()
            .unwrap_or_else(|error| panic!("wait: {error}"));
        let errors = String::from_utf8_lossy(&output.stderr).into_owned();
        (output, errors)
    }
}

/// Everything that arrives until the server closes the connection.
fn read(mut stream: TcpStream) -> String {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(20)));
    let mut text = String::new();
    let _ = stream.read_to_string(&mut text);
    text
}

#[test]
fn started_requests_are_answered() {
    for signal in ["-TERM", "-INT"] {
        let mut server = Server::start(&[]);
        let silent = TcpStream::connect(("127.0.0.1", server.port))
            .unwrap_or_else(|error| panic!("connect: {error}"));
        let slow = server.begin("/slow?seconds=0.7");
        server.signal(signal);
        // A client that never asks for anything does not delay the stop.
        let started = Instant::now();
        assert_eq!(read(silent), "");
        assert!(started.elapsed() < Duration::from_millis(600));
        assert!(TcpStream::connect(("127.0.0.1", server.port)).is_err());
        let answer = read(slow);
        assert!(answer.contains("connection: close"), "{answer}");
        assert!(answer.ends_with("finished"), "{answer}");
        let (output, errors) = server.finish();
        assert_eq!(errors, "");
        assert_eq!(output.status.code(), Some(0));
        // The program goes on after the server.
        assert_eq!(output.stdout, b"cleaned up\n");
    }
}

#[test]
fn long_requests_are_dropped() {
    let mut server = Server::start(&[("GRACE", "0.2")]);
    let slow = server.begin("/slow?seconds=60");
    server.signal("-TERM");
    assert_eq!(read(slow), "");
    let (output, errors) = server.finish();
    assert!(
        errors.contains("dropped unfinished after 200ms: 1"),
        "{errors}"
    );
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(output.stdout, b"cleaned up\n");
}

#[test]
fn busy_handlers_do_not_hold_the_process() {
    let mut server = Server::start(&[("GRACE", "0.2")]);
    let busy = server.begin("/busy");
    server.signal("-TERM");
    assert_eq!(read(busy), "");
    let (output, errors) = server.finish();
    assert!(errors.contains("still busy after 200ms"), "{errors}");
    assert_eq!(output.status.code(), Some(1));
}

#[test]
fn second_signal_stops_at_once() {
    let mut server = Server::start(&[("GRACE", "60")]);
    let slow = server.begin("/slow?seconds=60");
    server.signal("-TERM");
    // The server closed its port, so it has seen the first signal.
    while TcpStream::connect(("127.0.0.1", server.port)).is_ok() {
        thread::sleep(Duration::from_millis(5));
    }
    server.signal("-TERM");
    assert_eq!(read(slow), "");
    assert_eq!(server.finish().0.status.code(), Some(130));
}

#[test]
fn requests_and_failures_are_logged() {
    let path = std::env::temp_dir().join(format!("rslpython-log-{}", std::process::id()));
    let name = path.to_string_lossy().into_owned();
    let server = Server::start(&[("LOG", &name)]);
    let failed = server.send("/fail?secret=1");
    thread::sleep(Duration::from_millis(200));
    server.signal("-TERM");
    assert!(read(failed).starts_with("HTTP/1.1 500"));
    let (_, errors) = server.finish();
    assert_eq!(errors, "");
    let log = std::fs::read_to_string(&path).unwrap_or_default();
    let _ = std::fs::remove_file(&path);
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(lines.len(), 3, "{log}");
    assert!(lines[0].contains(r#""logger": "late", "message": "checking", "user": 7"#));
    assert!(lines[1].contains(
        r#""error": "ZeroDivisionError: division by zero", "trace": ["fail (main.rspy:"#
    ));
    assert!(lines[2].contains(r#""level": "INFO", "logger": "http""#));
    assert!(lines[2].contains(r#""method": "GET", "path": "/fail", "status": 500, "ms": "#));
}
