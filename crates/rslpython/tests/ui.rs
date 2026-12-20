//! UI tests for successful programs and diagnostics.

use std::fs;
use std::path::{Path, PathBuf};

use rsl_diagnostics::{SourceFile, render_diagnostics_plain};
use rsl_types::check_source;
use rsl_vm::run_source;

fn ui_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/ui")
}

fn read_case(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
}

#[test]
fn ui_success_cases() {
    check_outputs(&ui_dir().join("pass"));
}

/// The expected outputs were written by `CPython`, see `scripts/compat.py`.
#[test]
fn cpython_compatibility() {
    check_outputs(&ui_dir().join("../compat"));
}

fn check_outputs(dir: &Path) {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .unwrap_or_else(|error| panic!("read {}: {error}", dir.display()))
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("rspy"))
        .collect();
    entries.sort();
    assert!(!entries.is_empty(), "no cases in {}", dir.display());
    for path in entries {
        // The expected output has paths of Unix.
        if cfg!(windows) && path.ends_with("compat/paths.rspy") {
            continue;
        }
        let source = read_case(&path);
        let output = run_source(&source);
        assert!(
            !output.diagnostics.has_errors(),
            "{} failed:\n{}",
            path.display(),
            render_diagnostics_plain(
                &SourceFile::new(path.display().to_string(), source),
                output.diagnostics.diagnostics()
            )
        );
        let expected_path = path.with_extension("stdout");
        assert!(
            expected_path.exists(),
            "{} is missing",
            expected_path.display()
        );
        let expected = read_case(&expected_path);
        assert_eq!(output.stdout, expected, "{}", path.display());
    }
}

#[test]
fn ui_fail_cases() {
    let dir = ui_dir().join("fail");
    let mut entries: Vec<_> = fs::read_dir(&dir)
        .unwrap_or_else(|error| panic!("read {}: {error}", dir.display()))
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("rspy"))
        .collect();
    entries.sort();
    for path in entries {
        let source = read_case(&path);
        let checked = check_source(&source);
        let ran = run_source(&source);
        assert!(
            checked.diagnostics.has_errors() || ran.diagnostics.has_errors(),
            "{} unexpectedly succeeded",
            path.display()
        );
        let diagnostics = if checked.diagnostics.has_errors() {
            checked.diagnostics
        } else {
            ran.diagnostics
        };
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("case.rspy");
        let rendered = render_diagnostics_plain(
            &SourceFile::new(file_name, source),
            diagnostics.diagnostics(),
        );
        let snapshot_name = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("case");
        insta::assert_snapshot!(snapshot_name, rendered);
    }
}
