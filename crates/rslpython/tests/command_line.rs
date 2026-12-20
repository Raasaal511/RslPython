//! Tests of arguments and exit codes of the command line.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

/// A directory for the files of one test, removed at the end.
struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "rslpython_cli_{name}_{}_{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).unwrap_or_else(|error| panic!("create dir: {error}"));
        Self(path)
    }

    fn file(&self, name: &str, text: &str) -> String {
        let path = self.0.join(name);
        std::fs::write(&path, text).unwrap_or_else(|error| panic!("write file: {error}"));
        path.to_string_lossy().into_owned()
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_rslpython"))
            .args(args)
            .current_dir(&self.0)
            .env_remove("RSLPYTHONPATH")
            .stdin(Stdio::null())
            .output()
            .unwrap_or_else(|error| panic!("run rslpython: {error}"))
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).replace("\r\n", "\n")
}

/// Runs a program from `-c` and returns its exit code, standard output, and error output.
fn inline(source: &str) -> (Option<i32>, String, String) {
    let dir = Dir::new("inline");
    let output = dir.run(&["-c", &format!("import sys\n{source}")]);
    (
        output.status.code(),
        text(&output.stdout),
        text(&output.stderr),
    )
}

#[test]
fn file_gets_the_arguments_after_it() {
    let dir = Dir::new("file");
    let file = dir.file(
        "show.rspy",
        "import sys\nprint(sys.argv[1:])\nprint(sys.argv[0].endswith('show.rspy'))\n",
    );
    let output = dir.run(&[&file, "a", "-b", "--c", "--check", "test"]);
    assert_eq!(
        text(&output.stdout),
        "['a', '-b', '--c', '--check', 'test']\nTrue\n"
    );
    assert_eq!(output.status.code(), Some(0));
}

#[test]
fn argv_zero_is_the_path_as_typed() {
    let dir = Dir::new("typed");
    dir.file("show.rspy", "import sys\nprint(sys.argv)\n");
    let output = dir.run(&["show.rspy"]);
    assert_eq!(text(&output.stdout), "['show.rspy']\n");
}

#[test]
fn inline_program_gets_the_arguments() {
    let dir = Dir::new("c");
    let output = dir.run(&["-c", "import sys\nprint(sys.argv)", "a", "-b", "--disasm"]);
    assert_eq!(text(&output.stdout), "['-c', 'a', '-b', '--disasm']\n");
    let output = dir.run(&["-c", "import sys\nprint(sys.argv)"]);
    assert_eq!(text(&output.stdout), "['-c']\n");
}

#[test]
fn options_before_the_file_still_work() {
    let dir = Dir::new("options");
    let file = dir.file("bad.rspy", "x: int = 'a'\n");
    assert_eq!(dir.run(&["--check", &file]).status.code(), Some(1));
    let good = dir.file("good.rspy", "print(1)\n");
    assert_eq!(dir.run(&["--check", &good]).status.code(), Some(0));
    assert!(text(&dir.run(&["--disasm", &good]).stdout).contains("print"));
    assert_ne!(dir.run(&["--nonsense", &good]).status.code(), Some(0));
}

#[test]
fn exit_codes() {
    assert_eq!(inline("sys.exit()").0, Some(0));
    assert_eq!(inline("sys.exit(None)").0, Some(0));
    assert_eq!(inline("sys.exit(3)").0, Some(3));
    assert_eq!(inline("exit(4)").0, Some(4));
    assert_eq!(inline("quit(5)").0, Some(5));
    assert_eq!(inline("raise SystemExit(6)").0, Some(6));
    assert_eq!(inline("raise SystemExit").0, Some(0));
    assert_eq!(inline("sys.exit(True)").0, Some(1));
}

#[test]
fn exit_code_wraps_like_the_system() {
    assert_eq!(inline("sys.exit(256)").0, Some(0));
    assert_eq!(inline("sys.exit(257)").0, Some(1));
    assert_eq!(inline("sys.exit(-1)").0, Some(255));
    assert_eq!(inline("sys.exit(2**100 + 7)").0, Some(7));
    assert_eq!(inline("sys.exit(-(2**100))").0, Some(0));
}

#[test]
fn text_goes_to_the_error_output() {
    let (code, stdout, stderr) = inline("print('before')\nsys.exit('went wrong')");
    assert_eq!(
        (code, stdout.as_str(), stderr.as_str()),
        (Some(1), "before\n", "went wrong\n")
    );
}

#[test]
fn uncaught_error_is_one_and_exit_is_silent() {
    let (code, _, stderr) = inline("{}['a']");
    assert_eq!(code, Some(1));
    assert!(stderr.contains("KeyError"), "{stderr}");
    let (code, stdout, stderr) = inline("print('x')\nsys.exit(2)");
    assert_eq!(
        (code, stdout.as_str(), stderr.as_str()),
        (Some(2), "x\n", "")
    );
}

#[test]
fn finally_runs_and_exception_does_not_catch_exit() {
    let source = "
def work():
    try:
        sys.exit(9)
    except Exception:
        print('wrong')
    finally:
        print('finally')

try:
    work()
finally:
    print('outer')
";
    let (code, stdout, stderr) = inline(source);
    assert_eq!(
        (code, stdout.as_str(), stderr.as_str()),
        (Some(9), "finally\nouter\n", "")
    );
}

#[test]
fn exit_can_be_caught_by_its_name() {
    let (code, stdout, _) =
        inline("try:\n    sys.exit(8)\nexcept SystemExit as e:\n    print(e.code)\n");
    assert_eq!((code, stdout.as_str()), (Some(0), "8\n"));
}

#[test]
fn repl_ends_with_the_code_of_exit() {
    for (input, expected) in [
        ("exit()\n", 0),
        ("exit(3)\nprint(1)\n", 3),
        ("import sys\nsys.exit(4)\n", 4),
        ("quit()\n", 0),
    ] {
        let mut child = Command::new(env!("CARGO_BIN_EXE_rslpython"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap_or_else(|error| panic!("run rslpython: {error}"));
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(input.as_bytes());
        }
        let output = child
            .wait_with_output()
            .unwrap_or_else(|error| panic!("wait: {error}"));
        assert_eq!(output.status.code(), Some(expected), "{input:?}");
        assert!(!text(&output.stdout).contains("\n1\n"), "{input:?}");
    }
}

#[test]
fn exit_inside_a_test_fails_only_that_test() {
    let dir = Dir::new("tests");
    dir.file(
        "test_exit.rspy",
        "import sys\n\ndef test_exit():\n    sys.exit(3)\n\ndef test_after():\n    assert True\n",
    );
    let output = dir.run(&["test"]);
    assert_eq!(output.status.code(), Some(1));
    let stdout = text(&output.stdout);
    assert!(stdout.contains("test_exit"), "{stdout}");
    assert!(stdout.contains("SystemExit"), "{stdout}");
    assert!(stdout.contains("test_after"), "{stdout}");
}

#[test]
fn os_environ_is_shared_with_the_program() {
    let dir = Dir::new("environ");
    let file = dir.file(
        "env.rspy",
        "import os\nprint(os.environ['RSLPY_CLI_VALUE'], os.getenv('RSLPY_CLI_VALUE'))\nos.environ['RSLPY_CLI_VALUE'] = 'b'\nprint(os.getenv('RSLPY_CLI_VALUE'))\n",
    );
    let output = Command::new(env!("CARGO_BIN_EXE_rslpython"))
        .arg(&file)
        .env("RSLPY_CLI_VALUE", "a")
        .output()
        .unwrap_or_else(|error| panic!("run rslpython: {error}"));
    assert_eq!(text(&output.stdout), "a a\nb\n");
}
