//! Tests of commands that work with a whole project: packages, `test`, and `--check`.

use std::path::PathBuf;
use std::process::{Command, Output};

fn run(args: &[&str]) -> Output {
    let project = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/project");
    Command::new(env!("CARGO_BIN_EXE_rslpython"))
        .args(args)
        .current_dir(project)
        .env_remove("RSLPYTHONPATH")
        .output()
        .unwrap_or_else(|error| panic!("run rslpython: {error}"))
}

/// Text that does not depend on the system and the speed of the computer.
fn stable(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes)
        .replace("\r\n", "\n")
        .replace('\\', "/");
    let mut lines = Vec::new();
    for line in text.lines() {
        let words: Vec<&str> = line.split(' ').collect();
        let mut kept = Vec::new();
        for (index, word) in words.iter().enumerate() {
            let is_time = words
                .get(index + 1)
                .is_some_and(|unit| unit.starts_with("ms"));
            kept.push(if is_time { "N" } else { word });
        }
        lines.push(kept.join(" "));
    }
    lines.join("\n")
}

#[test]
fn packages_are_imported() {
    let output = run(&["main.rspy"]);
    assert_eq!(String::from_utf8_lossy(&output.stderr), "");
    insta::assert_snapshot!("project_main", stable(&output.stdout));
}

#[test]
fn failed_tests_are_explained() {
    let output = run(&["test"]);
    assert_eq!(output.status.code(), Some(1));
    insta::assert_snapshot!("project_tests", stable(&output.stdout));
}

#[test]
fn tests_are_filtered() {
    let output = run(&["test", "tests/test_users.rspy", "-k", "TestThings.test_b"]);
    assert_eq!(output.status.code(), Some(0));
    insta::assert_snapshot!("project_filtered", stable(&output.stdout));
    let output = run(&["test", "plain"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(stable(&output.stderr), "no tests found");
}

#[test]
fn directories_are_checked() {
    let output = run(&["--check", "."]);
    assert_eq!(output.status.code(), Some(1));
    let errors = String::from_utf8_lossy(&output.stderr);
    assert_eq!(errors.matches("Error:").count(), 1, "{errors}");
    assert_eq!(run(&["--check", "app"]).status.code(), Some(0));
}

/// Runs a program in a new directory and returns what it wrote there as `out.txt`.
fn written_by(name: &str, source: &str) -> (Output, String) {
    let dir = std::env::temp_dir().join(format!("rslpython_{name}_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap_or_else(|error| panic!("create directory: {error}"));
    let program = dir.join("main.rspy");
    std::fs::write(&program, source).unwrap_or_else(|error| panic!("write program: {error}"));
    let output = Command::new(env!("CARGO_BIN_EXE_rslpython"))
        .arg(&program)
        .current_dir(&dir)
        .env_remove("RSLPYTHONPATH")
        .output()
        .unwrap_or_else(|error| panic!("run rslpython: {error}"));
    let text = std::fs::read_to_string(dir.join("out.txt")).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&dir);
    (output, text)
}

#[test]
fn files_that_stay_open_are_written_when_the_program_ends() {
    let program = "
f = open('out.txt', 'w')
f.write('first\\n')
print('second', file=f)
g = open('other.txt', 'w')
g.write('x')
g.close()
";
    let (output, text) = written_by("ends", program);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(text, "first\nsecond\n");
}

#[test]
fn files_that_stay_open_are_written_when_the_program_fails() {
    let program = "
f = open('out.txt', 'w')
f.write('before the error')
raise ValueError('stop')
";
    let (output, text) = written_by("fails", program);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(text, "before the error");
}

#[test]
fn files_of_a_function_are_written_when_it_returns() {
    let program = "
def save():
    f = open('out.txt', 'w')
    f.write('kept')


save()
";
    let (_, text) = written_by("returns", program);
    assert_eq!(text, "kept");
}

#[test]
fn standard_input_is_shared_with_input() {
    let program = "
import sys
source = sys.stdin
print(repr(source.readline()), repr(input()), repr(source.readline()), repr(list(source)))
";
    let mut child = Command::new(env!("CARGO_BIN_EXE_rslpython"))
        .args(["-c", program])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap_or_else(|error| panic!("run rslpython: {error}"));
    if let Some(mut stdin) = child.stdin.take() {
        use std::io::Write as _;
        let _ = stdin.write_all(b"a\r\nb\nc\r\nd\ne");
    }
    let output = child
        .wait_with_output()
        .unwrap_or_else(|error| panic!("wait: {error}"));
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "'a\\n' 'b' 'c\\n' ['d\\n', 'e']"
    );
}

fn run_imports(args: &[&str]) -> Output {
    let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/imports");
    Command::new(env!("CARGO_BIN_EXE_rslpython"))
        .args(args)
        .current_dir(directory)
        .env_remove("RSLPYTHONPATH")
        .output()
        .unwrap_or_else(|error| panic!("run rslpython: {error}"))
}

#[test]
fn imported_classes_are_checked() {
    let checked = run_imports(&["--check", "bad.rspy"]);
    assert_eq!(checked.status.code(), Some(1));
    insta::assert_snapshot!("imports_bad", stable(&checked.stderr));
    // The same mistakes stop the program before it starts.
    let output = run_imports(&["bad.rspy"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(stable(&output.stderr), stable(&checked.stderr));
}

#[test]
fn correct_uses_of_imported_classes_pass() {
    for (program, printed) in [
        ("good.rspy", "annann 7\nlevel 3 anything\n6 main 3"),
        ("members.rspy", "5 True nowhere\nbob! 40 True"),
    ] {
        let output = run_imports(&[program]);
        assert_eq!(String::from_utf8_lossy(&output.stderr), "");
        assert_eq!(stable(&output.stdout), printed);
    }
    let output = run_imports(&["--check", "."]);
    let errors = stable(&output.stderr);
    assert_eq!(
        errors.matches("Error:").count(),
        errors.matches("bad.rspy").count(),
        "{errors}"
    );
}
