//! The `rslpython test` command.

use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rsl_diagnostics::{Diagnostic, SourceFile, render_diagnostics};
use rsl_vm::{FileResult, Session};

use crate::files;

/// Failed test or file, shown after all results.
struct Failure {
    title: String,
    source: Arc<SourceFile>,
    diagnostics: Vec<Diagnostic>,
    stdout: String,
}

/// Runs the tests of the given files and directories.
pub fn run(paths: Vec<PathBuf>, filter: &str) -> ExitCode {
    let paths = if paths.is_empty() {
        vec![PathBuf::from(".")]
    } else {
        paths
    };
    let mut files = Vec::new();
    for path in paths {
        if path.is_dir() {
            files.extend(files::find(&path, &|name| {
                name.starts_with("test_") || name.ends_with("_test")
            }));
        } else if path.is_file() {
            files.push(path);
        } else {
            eprintln!("rslpython: no such file or directory: {}", path.display());
            return ExitCode::from(1);
        }
    }
    let started = Instant::now();
    let mut passed = 0;
    let mut failures = Vec::new();
    for path in files {
        let shown = path.strip_prefix(".").unwrap_or(&path).to_path_buf();
        let file = match SourceFile::read(&shown) {
            Ok(file) => file,
            Err(error) => {
                eprintln!("failed to read {}: {error}", shown.display());
                return ExitCode::from(1);
            }
        };
        // Every file gets its own interpreter, so files cannot affect each other.
        let mut session = Session::new();
        if let Some(parent) = shown.parent() {
            session.add_search_path(parent);
        }
        if let Ok(current) = std::env::current_dir() {
            session.add_search_path(current);
        }
        let result = session.run_tests(&file, filter);
        if result.failure.is_some() || !result.tests.is_empty() {
            passed += report(&shown.display().to_string(), result, &mut failures);
        }
    }
    for failure in &failures {
        anstream::println!("\n\x1b[1m{}\x1b[0m", failure.title);
        let rendered = render_diagnostics(&failure.source, &failure.diagnostics);
        anstream::print!("{rendered}");
        if !failure.stdout.is_empty() {
            anstream::println!("Printed:\n{}", failure.stdout.trim_end());
        }
    }
    summary(passed, failures.len(), started.elapsed())
}

/// Prints the results of a file and returns the number of passed tests.
fn report(path: &str, result: FileResult, failures: &mut Vec<Failure>) -> usize {
    let mut passed = 0;
    anstream::println!("{path}");
    for test in result.tests {
        let time = milliseconds(test.duration);
        if let Some((source, diagnostics)) = test.failure {
            anstream::println!("  \x1b[31mFAIL\x1b[0m  {} ({time})", test.name);
            failures.push(Failure {
                title: format!("{path}: {}", test.name),
                source,
                diagnostics,
                stdout: test.stdout,
            });
        } else {
            anstream::println!("  \x1b[32mok\x1b[0m    {} ({time})", test.name);
            passed += 1;
        }
        let _ = anstream::stdout().flush();
    }
    if let Some((source, diagnostics)) = result.failure {
        anstream::println!("  \x1b[31mFAIL\x1b[0m  the file did not run to the end");
        failures.push(Failure {
            title: path.to_string(),
            source,
            diagnostics,
            stdout: result.stdout,
        });
    }
    passed
}

fn summary(passed: usize, failed: usize, duration: Duration) -> ExitCode {
    let time = milliseconds(duration);
    if failed > 0 {
        anstream::println!("\n\x1b[31m{failed} failed\x1b[0m, {passed} passed in {time}");
        return ExitCode::from(1);
    }
    if passed == 0 {
        eprintln!("no tests found");
        return ExitCode::from(1);
    }
    anstream::println!("\n\x1b[32m{passed} passed\x1b[0m in {time}");
    ExitCode::SUCCESS
}

fn milliseconds(duration: Duration) -> String {
    format!("{:.1} ms", duration.as_secs_f64() * 1000.0)
}
