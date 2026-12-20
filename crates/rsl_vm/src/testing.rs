//! Runs the tests of one file.
//!
//! The names follow `pytest`, so the same file can run under `CPython` too.

use std::sync::Arc;
use std::time::{Duration, Instant};

use rsl_compiler::{Mode, compile_source_in};
use rsl_diagnostics::{Diagnostic, SourceFile};

use crate::Session;
use crate::error::Result;
use crate::modules::Output;
use crate::value::{Class, Function, Value};

/// Outcome of one test.
#[derive(Clone, Debug)]
pub struct TestResult {
    /// `test_name` or `TestClass.test_name`.
    pub name: String,
    /// Why the test failed, with the file that the diagnostics point into.
    pub failure: Option<(Arc<SourceFile>, Vec<Diagnostic>)>,
    /// What the test printed.
    pub stdout: String,
    /// How long it took.
    pub duration: Duration,
}

/// Outcome of one file.
#[derive(Clone, Debug)]
pub struct FileResult {
    /// Why the file could not run, with the file that the diagnostics point into.
    pub failure: Option<(Arc<SourceFile>, Vec<Diagnostic>)>,
    /// What the file printed outside tests.
    pub stdout: String,
    /// Tests in the order of the file.
    pub tests: Vec<TestResult>,
}

type Failure = (Arc<SourceFile>, Vec<Diagnostic>);

impl Session {
    /// Runs the tests of a file whose names contain `filter`.
    pub fn run_tests(&mut self, source: &SourceFile, filter: &str) -> FileResult {
        let source = Arc::new(source.clone());
        let compiled = compile_source_in(&source, &self.vm.type_env("", &source.name), Mode::Test);
        let Some(chunk) = compiled.module else {
            let found = compiled.diagnostics.diagnostics().to_vec();
            return FileResult {
                failure: Some((source, found)),
                stdout: String::new(),
                tests: Vec::new(),
            };
        };
        let mut failure = self
            .vm
            .run_module(&chunk, self.namespace)
            .err()
            .map(|raised| self.failure(&source, *raised));
        let mut tests = Vec::new();
        if failure.is_none() {
            failure = self.hook(&source, "setup_module");
        }
        let stdout = self.captured();
        if failure.is_none() {
            for (name, value) in self.members(&source) {
                self.run_named(&source, filter, &name, &value, &mut tests);
            }
            failure = self.hook(&source, "teardown_module");
        }
        FileResult {
            failure,
            stdout: stdout + &self.captured(),
            tests,
        }
    }

    fn run_named(
        &mut self,
        source: &Arc<SourceFile>,
        filter: &str,
        name: &str,
        value: &Value,
        tests: &mut Vec<TestResult>,
    ) {
        match value {
            Value::Function(_) if name.starts_with("test") && name.contains(filter) => {
                let test = self.run_test(source, name.to_string(), |session| {
                    session.call_hook("setup_function")?;
                    let outcome = session.vm.call(value, Vec::new()).map(|_| ());
                    let cleanup = session.call_hook("teardown_function");
                    outcome.and(cleanup)
                });
                tests.push(test);
            }
            Value::Class(class) if name.starts_with("Test") => {
                for method in methods(class) {
                    let full = format!("{name}.{method}");
                    if !full.contains(filter) {
                        continue;
                    }
                    let test = self.run_test(source, full, |session| {
                        let object = session.vm.call(value, Vec::new())?;
                        session.call_method_hook(class, &object, "setup_method")?;
                        let outcome = session.vm.call_method(&object, &method, Vec::new());
                        let cleanup = session.call_method_hook(class, &object, "teardown_method");
                        outcome.and(cleanup)
                    });
                    tests.push(test);
                }
            }
            _ => {}
        }
    }

    fn run_test(
        &mut self,
        source: &Arc<SourceFile>,
        name: String,
        run: impl FnOnce(&mut Self) -> Result<()>,
    ) -> TestResult {
        let started = Instant::now();
        let outcome = run(self);
        let duration = started.elapsed();
        TestResult {
            name,
            failure: outcome.err().map(|raised| self.failure(source, *raised)),
            stdout: self.captured(),
            duration,
        }
    }

    fn failure(&mut self, source: &Arc<SourceFile>, raised: crate::error::Raise) -> Failure {
        let text = self.vm.describe_raise(&raised);
        let (diagnostic, origin) = raised.into_diagnostic(text);
        (
            origin.unwrap_or_else(|| Arc::clone(source)),
            vec![diagnostic],
        )
    }

    fn hook(&mut self, source: &Arc<SourceFile>, name: &str) -> Option<Failure> {
        let raised = self.call_hook(name).err()?;
        Some(self.failure(source, *raised))
    }

    /// Calls a function of the test file if there is one.
    fn call_hook(&mut self, name: &str) -> Result<()> {
        match self.vm.global(self.namespace, name) {
            Some(function @ Value::Function(_)) => self.vm.call(&function, Vec::new()).map(|_| ()),
            _ => Ok(()),
        }
    }

    fn call_method_hook(&mut self, class: &Class, object: &Value, name: &str) -> Result<()> {
        if class.lookup(name).is_none() {
            return Ok(());
        }
        self.vm.call_method(object, name, Vec::new()).map(|_| ())
    }

    /// Lists functions and classes that the file itself defines, in order.
    fn members(&self, source: &Arc<SourceFile>) -> Vec<(String, Value)> {
        let mut found: Vec<(usize, String, Value)> = self
            .vm
            .globals_of(self.namespace)
            .filter_map(|(name, value)| {
                let place = match value {
                    Value::Function(function) => place(function, source),
                    Value::Class(class) => {
                        let members = class.members.borrow();
                        let functions = members.values().filter_map(|member| match member {
                            Value::Function(function) => place(function, source),
                            _ => None,
                        });
                        functions.min()
                    }
                    _ => None,
                };
                place.map(|place| (place, name.to_string(), value.clone()))
            })
            .collect();
        found.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
        found
            .into_iter()
            .map(|(_, name, value)| (name, value))
            .collect()
    }

    fn captured(&mut self) -> String {
        match &mut self.vm.output {
            Output::Capture(text) => std::mem::take(text),
            Output::Stdout(..) => String::new(),
        }
    }
}

/// Position of a function in the test file, or `None` when it comes from another one.
fn place(function: &Function, source: &Arc<SourceFile>) -> Option<usize> {
    let chunk = &function.code.linked.chunk;
    let own = Arc::ptr_eq(&chunk.source, source);
    own.then(|| chunk.spans.first().map_or(0, |span| span.range().start))
}

/// Lists test methods, the ones of base classes first.
fn methods(class: &Class) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    let own = std::iter::once(class);
    let ancestors = class.ancestors.iter().rev().map(AsRef::as_ref);
    for class in ancestors.chain(own) {
        let members = class.members.borrow();
        let mut found: Vec<(usize, &str)> = members
            .iter()
            .filter(|(name, _)| name.as_str().starts_with("test"))
            .filter_map(|(name, value)| match value {
                Value::Function(function) => {
                    let spans = &function.code.linked.chunk.spans;
                    let start = spans.first().map_or(0, |span| span.range().start);
                    Some((start, name.as_str()))
                }
                _ => None,
            })
            .collect();
        found.sort_unstable();
        for (_, name) in found {
            if !names.iter().any(|known| known == name) {
                names.push(name.to_string());
            }
        }
    }
    names
}
