//! Explicit workers with isolated heaps and copied values.

use std::sync::{Arc, Mutex, PoisonError};
use std::thread;

use crate::builtins::natives;
use crate::error::{DETAILS, Location, Raise, Result, raise, type_error};
use crate::http::Pending;
use crate::interp::Vm;
use crate::modules::Output;
use crate::stream;
use crate::value::{Native, Sym, Value};
use crate::wire::Snapshot;

/// Stack of a worker thread. Deeply nested data is copied and dropped recursively.
pub const STACK: usize = 64 * 1024 * 1024;

/// Functions of the `task` module.
pub static FUNCTIONS: &[Native] = natives! {
    "run"("function", "argument") 1 run;
    "map"("function", "items") 2 map;
};

/// `task.together`.
pub static TOGETHER: Native = Native {
    name: "together",
    params: &[],
    required: 0,
    variadic: true,
    function: together,
};

/// Failure that can cross threads.
#[derive(Clone, Debug)]
pub struct Failure {
    /// Exception class name.
    pub kind: &'static str,
    /// Message.
    pub message: String,
    /// Where it was raised.
    pub origin: Option<Location>,
    /// Fields of a `PostgresError`.
    pub details: Vec<(&'static str, String)>,
}

impl Failure {
    /// Creates a failure of any kind.
    pub fn new(kind: &'static str, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            origin: None,
            details: Vec::new(),
        }
    }

    /// Creates a network failure.
    pub fn http(message: impl Into<String>) -> Self {
        Self::new("HttpError", message)
    }

    /// Converts the failure into an exception of this thread.
    pub fn into_raise(self) -> Box<Raise> {
        let mut raised = raise(self.kind, self.message);
        raised.origin = self.origin;
        raised.details = self.details;
        raised
    }

    fn from_raise(vm: &mut Vm, raised: Box<Raise>) -> Self {
        let origin = raised.origin.clone();
        let text = vm.describe_raise(&raised);
        let Value::Instance(instance) = vm.exception_object(*raised) else {
            return Self::http(text);
        };
        // A class defined by the program does not exist here, so use its closest builtin.
        let class = std::iter::once(&instance.class)
            .chain(&instance.class.ancestors)
            .find_map(|class| {
                rsl_types::EXCEPTIONS
                    .iter()
                    .find(|(name, _)| *name == class.name)
            });
        let kind = class.map_or("RuntimeError", |(name, _)| *name);
        let mut details = Vec::new();
        if kind == "PostgresError" {
            for name in DETAILS {
                if let Some(Value::Str(text)) = instance.field(Sym::new(name)) {
                    details.push((name, text.to_string()));
                }
            }
        }
        if let Some(Value::Tuple(args)) = instance.field(Sym::new("args"))
            && let [Value::Str(message)] = args.as_slice()
        {
            // `KeyError` shows its argument quoted, so send the argument itself.
            return Self {
                kind,
                message: message.to_string(),
                origin,
                details,
            };
        }
        let message = text
            .strip_prefix(&format!("{kind}: "))
            .map_or_else(|| text.clone(), str::to_string);
        Self {
            kind,
            message,
            origin,
            details,
        }
    }
}

/// Function call prepared for another thread.
#[derive(Debug)]
pub struct Job {
    program: Arc<Snapshot>,
    args: Snapshot,
}

impl Job {
    /// Runs the call in a new interpreter.
    pub fn execute(self) -> std::result::Result<Snapshot, Failure> {
        let mut worker = Worker::new(&self.program);
        worker.execute(self.args)
    }
}

struct Worker {
    vm: Vm,
    function: Value,
}

impl Worker {
    fn new(program: &Snapshot) -> Self {
        let (vm, roots) = program.restore(Output::stdout());
        Self {
            vm,
            function: roots.into_iter().next().unwrap_or(Value::None),
        }
    }

    fn execute(&mut self, args: Snapshot) -> std::result::Result<Snapshot, Failure> {
        let result = self
            .vm
            .call(&self.function, args.into_values())
            .and_then(|value| Snapshot::plain(&[value]));
        self.vm.output.flush();
        result.map_err(|raised| Failure::from_raise(&mut self.vm, raised))
    }
}

fn run(vm: &mut Vm, args: &[Value]) -> Result {
    let job = Job {
        program: Arc::new(program(vm, &args[0])?),
        args: Snapshot::plain(&args[1..])?,
    };
    vm.pending(Pending::Task(Box::new(job)))
}

fn map(vm: &mut Vm, args: &[Value]) -> Result {
    let program = program(vm, &args[0])?;
    let items = vm.collect(&args[1])?;
    let jobs = items
        .iter()
        .map(|item| Snapshot::plain(std::slice::from_ref(item)).map(|args| (0, args)))
        .collect::<Result<_>>()?;
    vm.output.flush();
    run_all(vec![program], jobs)
}

fn together(vm: &mut Vm, args: &[Value]) -> Result {
    if args.is_empty() {
        return Err(type_error("together() takes at least one function"));
    }
    let programs = args
        .iter()
        .map(|function| program(vm, function))
        .collect::<Result<Vec<_>>>()?;
    let jobs = (0..programs.len())
        .map(|index| Snapshot::plain(&[]).map(|args| (index, args)))
        .collect::<Result<_>>()?;
    vm.output.flush();
    run_all(programs, jobs)
}

fn program(vm: &Vm, function: &Value) -> Result<Snapshot> {
    if !matches!(function, Value::Function(_) | Value::Method(_)) {
        return Err(type_error(format!(
            "expected a function, found `{}`",
            function.type_name()
        )));
    }
    Snapshot::program(vm, std::slice::from_ref(function))
}

/// Runs `(program, arguments)` pairs in parallel and keeps their order.
fn run_all(programs: Vec<Snapshot>, jobs: Vec<(usize, Snapshot)>) -> Result {
    let count = jobs.len();
    let queue = Mutex::new(jobs.into_iter().enumerate());
    let results: Mutex<Vec<Option<std::result::Result<Snapshot, Failure>>>> =
        Mutex::new((0..count).map(|_| None).collect());
    let spawned = thread::scope(|scope| {
        for _ in 0..worker_limit().min(count) {
            thread::Builder::new()
                .stack_size(STACK)
                .spawn_scoped(scope, || {
                    // A worker keeps its interpreter while the function stays the same.
                    let mut worker: Option<(usize, Worker)> = None;
                    loop {
                        let next = queue.lock().unwrap_or_else(PoisonError::into_inner).next();
                        let Some((index, (program, args))) = next else {
                            break;
                        };
                        let reusable = worker.take().filter(|(current, _)| *current == program);
                        let mut current =
                            reusable.map_or_else(|| Worker::new(&programs[program]), |(_, it)| it);
                        let outcome = current.execute(args);
                        results.lock().unwrap_or_else(PoisonError::into_inner)[index] =
                            Some(outcome);
                        worker = Some((program, current));
                    }
                    stream::flush_all();
                })?;
        }
        std::io::Result::Ok(())
    });
    spawned.map_err(|error| raise("OSError", format!("cannot start a worker: {error}")))?;
    let mut values = Vec::with_capacity(count);
    for result in results.into_inner().unwrap_or_else(PoisonError::into_inner) {
        let snapshot = result
            .ok_or_else(|| raise("RuntimeError", "worker finished without a result"))?
            .map_err(Failure::into_raise)?;
        values.extend(snapshot.into_values());
    }
    Ok(Value::list(values))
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
