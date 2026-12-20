//! What `logging.rspy` cannot do in the language itself.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::sync::{LazyLock, Mutex, PoisonError};

use crate::builtins::{natives, option, text};
use crate::error::{Result, line_of, raise};
use crate::interp::Vm;
use crate::modules::Output;
use crate::percent::{self, Missing};
use crate::value::{Native, Sym, Value};

/// Log files by path. Interpreters of all workers append to the same ones.
static FILES: LazyLock<Mutex<HashMap<String, File>>> = LazyLock::new(Mutex::default);

pub static FUNCTIONS: &[Native] = natives! {
    "expand"("template", "values") 2 |vm, args| {
        let template = text(&args[0], "logging")?;
        percent::format(vm, &template, &args[1], Missing::Dash).map(Value::str)
    };
    "pid"() 0 |_, _| Ok(Value::Int(std::process::id().into()));
    "trail"("error") 1 |_, args| Ok(trail(&args[0]));
    "write"("line", "path") 1 |vm, args| {
        let line = text(&args[0], "logging")?;
        let path = option(args, 1).map(|path| text(path, "logging filename")).transpose()?;
        write(vm, &line, path.as_deref().map(|path| &**path))?;
        Ok(Value::None)
    };
};

/// Functions that the HTTP server calls for every answer and for a failure.
///
/// There are none when the program did not configure logging.
pub fn server_functions(vm: &mut Vm) -> Option<(Value, Value)> {
    let module = vm.modules.get("logging")?.clone();
    let mut get = |name| vm.get_attr(&module, Sym::new(name)).ok();
    let functions = (get("_access")?, get("_failed")?);
    let config = get("_config")?;
    let ready = vm.get_attr(&config, Sym::new("ready")).ok()?;
    ready.is_truthy().then_some(functions)
}

/// Writes whole lines at once, so lines of different workers never mix.
fn write(vm: &mut Vm, line: &str, path: Option<&str>) -> Result<()> {
    let Some(path) = path else {
        if let Output::Capture(out) = &mut vm.output {
            out.push_str(line);
        } else {
            // Output that was printed earlier should also appear earlier.
            vm.output.flush();
            // A closed pipe is not an error of the program.
            let _ = std::io::stderr().lock().write_all(line.as_bytes());
        }
        return Ok(());
    };
    let failed = |error: std::io::Error| raise("OSError", format!("cannot write {path}: {error}"));
    let mut files = FILES.lock().unwrap_or_else(PoisonError::into_inner);
    let file = match files.entry(path.to_string()) {
        Entry::Occupied(entry) => entry.into_mut(),
        Entry::Vacant(entry) => {
            let opened = OpenOptions::new().create(true).append(true).open(path);
            entry.insert(opened.map_err(failed)?)
        }
    };
    let written = file.write_all(line.as_bytes());
    drop(files);
    written.map_err(failed)
}

/// Where an exception was raised and the calls it passed through, innermost first.
fn trail(error: &Value) -> Value {
    let Value::Instance(instance) = error else {
        return Value::list(Vec::new());
    };
    let origin = instance.origin.borrow();
    let places = origin
        .iter()
        .flat_map(|origin| std::iter::once(&origin.location).chain(origin.trace.iter().skip(1)));
    let lines = places.map(|place| {
        let line = line_of(&place.source.source, place.span);
        Value::str(format!("{} ({}:{line})", place.function, place.source.name))
    });
    Value::list(lines.collect())
}
