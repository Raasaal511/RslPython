//! Explicit workers with isolated heaps and copied values.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::thread;

use rsl_bytecode::ModuleBytecode;
use rsl_diagnostics::{Diagnostic, ErrorCode, Span};

use crate::wire::{SendValue, restore, snapshot};
use crate::{Builtin, Value, Vm};

/// Builds the `task` module.
#[must_use]
pub fn builtin_task() -> Value {
    let mut attrs = HashMap::new();
    attrs.insert("run".to_string(), Value::Builtin(Builtin::TaskRun));
    attrs.insert("map".to_string(), Value::Builtin(Builtin::TaskMap));
    attrs.insert(
        "together".to_string(),
        Value::Builtin(Builtin::TaskTogether),
    );
    Value::Module {
        name: "task".to_string(),
        attrs: std::rc::Rc::new(std::cell::RefCell::new(attrs)),
    }
}

/// Runs one function in a worker and waits for its result.
pub fn run(vm: &Vm, args: &[Value], span: Span) -> Result<Value, Diagnostic> {
    if args.is_empty() || args.len() > 2 {
        return Err(arity("run() takes a function and optional argument", span));
    }
    let function = function_index(&args[0], span)?;
    let call_args = if args.len() == 2 {
        vec![snapshot(&args[1], span)?]
    } else {
        Vec::new()
    };
    let job = Job::capture(vm, function, call_args);
    let result = thread::spawn(move || job.execute())
        .join()
        .map_err(|_| worker_panic(span))??;
    Ok(restore(result))
}

/// Runs one function for every item, in parallel, and keeps input order.
pub fn map(vm: &Vm, args: &[Value], span: Span) -> Result<Value, Diagnostic> {
    if args.len() != 2 {
        return Err(arity("map() takes a function and a list", span));
    }
    let function = function_index(&args[0], span)?;
    let Value::List(items) = &args[1] else {
        return Err(type_error("map() expected a list", span));
    };
    let snapshots = items
        .borrow()
        .iter()
        .map(|item| snapshot(item, span))
        .collect::<Result<Vec<_>, _>>()?;
    let jobs = snapshots
        .into_iter()
        .map(|item| Job::capture(vm, function, vec![item]))
        .collect();
    let results = run_jobs(jobs, span)?;
    Ok(Value::List(std::rc::Rc::new(std::cell::RefCell::new(
        results.into_iter().map(restore).collect(),
    ))))
}

/// Starts several zero-argument functions together and returns their results.
pub fn together(vm: &Vm, args: &[Value], span: Span) -> Result<Value, Diagnostic> {
    if args.is_empty() {
        return Err(arity("together() takes at least one function", span));
    }
    let jobs = args
        .iter()
        .map(|arg| {
            let function = function_index(arg, span)?;
            Ok(Job::capture(vm, function, Vec::new()))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let results = run_jobs(jobs, span)?;
    Ok(Value::List(std::rc::Rc::new(std::cell::RefCell::new(
        results.into_iter().map(restore).collect(),
    ))))
}

struct Job {
    module: ModuleBytecode,
    globals: Vec<(String, SendValue)>,
    function: u16,
    args: Vec<SendValue>,
}

impl Job {
    fn capture(vm: &Vm, function: u16, args: Vec<SendValue>) -> Self {
        let mut globals = Vec::new();
        for (name, value) in vm.globals.names.iter().zip(vm.globals.values.iter()) {
            let Some(value) = value else {
                continue;
            };
            if matches!(
                value,
                Value::Function(_) | Value::Builtin(_) | Value::Class(_) | Value::Module { .. }
            ) {
                continue;
            }
            if let Ok(copied) = snapshot(value, Span::point(0)) {
                globals.push((name.clone(), copied));
            }
        }
        Self {
            module: vm.module.clone(),
            globals,
            function,
            args,
        }
    }

    fn execute(self) -> Result<SendValue, Diagnostic> {
        let mut worker = Vm::empty();
        worker.install_module(self.module);
        for (name, value) in self.globals {
            let slot = worker.globals.slot(&name);
            worker
                .globals
                .store_slot(slot, restore(value), false, Span::point(0))?;
        }
        worker.install_builtin_modules();
        worker.bind_globals();
        let args = self.args.into_iter().map(restore).collect();
        worker.call_function(self.function, args, Span::point(0), None, None)?;
        worker.run_until(0)?;
        let value = worker.last_result.take().unwrap_or(Value::None);
        snapshot(&value, Span::point(0))
    }
}

fn run_jobs(jobs: Vec<Job>, span: Span) -> Result<Vec<SendValue>, Diagnostic> {
    if jobs.is_empty() {
        return Ok(Vec::new());
    }
    let workers = worker_limit().min(jobs.len()).max(1);
    let queue = Arc::new(Mutex::new(jobs.into_iter().enumerate().collect::<Vec<_>>()));
    let results = Arc::new(Mutex::new(vec![
        None;
        queue.lock().map_or(0, |jobs| jobs.len())
    ]));
    let mut handles = Vec::new();
    for _ in 0..workers {
        let queue = Arc::clone(&queue);
        let results = Arc::clone(&results);
        handles.push(thread::spawn(move || {
            loop {
                let next = queue.lock().ok().and_then(|mut queue| queue.pop());
                let Some((index, job)) = next else {
                    break;
                };
                let outcome = job.execute();
                if let Ok(mut results) = results.lock()
                    && let Some(slot) = results.get_mut(index)
                {
                    *slot = Some(outcome);
                }
            }
        }));
    }
    for handle in handles {
        handle.join().map_err(|_| worker_panic(span))?;
    }
    let mut ordered = Vec::new();
    let finished = results
        .lock()
        .map_err(|_| type_error("worker result lock failed", span))?;
    for slot in finished.iter() {
        match slot {
            Some(Ok(value)) => ordered.push(value.clone()),
            Some(Err(diagnostic)) => return Err(diagnostic.clone()),
            None => return Err(type_error("worker finished without a result", span)),
        }
    }
    drop(finished);
    Ok(ordered)
}

/// Worker count for CPU tasks and request handlers.
#[must_use]
pub fn worker_limit() -> usize {
    std::env::var("RSLPYTHON_WORKERS")
        .ok()
        .and_then(|value| value.parse().ok())
        .filter(|value| *value > 0)
        .unwrap_or_else(|| thread::available_parallelism().map_or(1, usize::from))
}

fn function_index(value: &Value, span: Span) -> Result<u16, Diagnostic> {
    match value {
        Value::Function(index) => Ok(*index),
        _ => Err(type_error("expected a function", span)),
    }
}

fn arity(message: &str, span: Span) -> Diagnostic {
    Diagnostic::error(ErrorCode::ArityMismatch, message, span)
}

fn type_error(message: &str, span: Span) -> Diagnostic {
    Diagnostic::error(ErrorCode::TypeError, message, span)
}

fn worker_panic(span: Span) -> Diagnostic {
    Diagnostic::error(ErrorCode::TypeError, "worker thread panicked", span)
}
