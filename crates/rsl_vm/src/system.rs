//! Module `sys`, program arguments, exit codes, and the native parts of `os`.
//!
//! Environment changes live in one overlay shared by all threads, because changing the real
//! environment of a process that runs threads is not safe.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{LazyLock, PoisonError, RwLock};

use num_bigint::BigInt;

use crate::builtins::{given, natives};
use crate::error::{Raise, Result, type_error};
use crate::interp::Vm;
use crate::stream;
use crate::value::{Native, Value};

/// Arguments of the program. Without one, the list holds an empty name.
static ARGUMENTS: RwLock<Vec<String>> = RwLock::new(Vec::new());

/// Changed variables of the environment. `None` means deleted.
static OVERLAY: LazyLock<RwLock<HashMap<String, Option<String>>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

/// Sets `sys.argv` for programs that run from now on.
pub fn set_arguments(arguments: Vec<String>) {
    *ARGUMENTS.write().unwrap_or_else(PoisonError::into_inner) = arguments;
}

/// How a program ends because of `SystemExit`.
#[derive(Debug)]
pub struct Exit {
    /// Code of the process.
    pub code: i32,
    /// Text for the error output.
    pub message: Option<String>,
}

/// Creates the exception of `exit()` and `sys.exit()`.
pub fn exit_error(vm: &Vm, code: Option<&Value>) -> Box<Raise> {
    let args = code.cloned().into_iter().collect();
    Raise::object(vm.new_exception("SystemExit", args))
}

/// The value of `SystemExit.code` for the arguments of the exception.
pub fn exit_code(args: &[Value]) -> Value {
    match args {
        [] => Value::None,
        [one] => one.clone(),
        many => Value::tuple(many.to_vec()),
    }
}

impl Vm {
    /// Returns how the program ends when the exception is `SystemExit`.
    pub fn system_exit(&mut self, raised: &Raise) -> Option<Exit> {
        let crate::error::Raised::Object(Value::Instance(instance)) = &raised.raised else {
            return None;
        };
        if !instance.class.inherits_name("SystemExit") {
            return None;
        }
        let args = match instance.field(crate::value::Sym::new("args")) {
            Some(Value::Tuple(args)) => args.to_vec(),
            _ => Vec::new(),
        };
        let code = exit_code(&args);
        let status = |code: i32| Exit {
            code,
            message: None,
        };
        Some(match &code {
            Value::None => status(0),
            Value::Bool(flag) => status(i32::from(*flag)),
            Value::Int(number) => status(u8::try_from(number & 0xff).map_or(1, i32::from)),
            Value::Big(number) => {
                let low = &**number & BigInt::from(0xff);
                status(i32::try_from(&low).unwrap_or(1))
            }
            other => Exit {
                code: 1,
                message: Some(self.str(other).unwrap_or_default()),
            },
        })
    }
}

fn arguments() -> Value {
    let arguments = ARGUMENTS.read().unwrap_or_else(PoisonError::into_inner);
    let items = if arguments.is_empty() {
        vec![Value::str("")]
    } else {
        arguments
            .iter()
            .map(|item| Value::str(item.as_str()))
            .collect()
    };
    Value::list(items)
}

/// Names of the module `sys` that are not functions.
pub fn constants() -> Vec<(&'static str, Value)> {
    let platform = if cfg!(windows) {
        "win32"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    };
    vec![
        ("argv", arguments()),
        ("platform", Value::str(platform)),
        ("stdin", stream::stdin()),
        ("stdout", stream::stdout()),
        ("stderr", stream::stderr()),
        ("maxsize", Value::Int(i64::MAX)),
        (
            "version",
            Value::str(format!("{} (rslpython)", env!("CARGO_PKG_VERSION"))),
        ),
    ]
}

pub static SYS: &[Native] = natives! {
    "exit"("code") 0 |vm, args| Err(exit_error(vm, given(args, 0)));
};

fn overlay_read<T>(read: impl FnOnce(&HashMap<String, Option<String>>) -> T) -> T {
    let guard = OVERLAY.read().unwrap_or_else(PoisonError::into_inner);
    read(&guard)
}

/// Name as the overlay stores it. Windows does not distinguish the case of names.
fn overlay_name(name: &str) -> String {
    if cfg!(windows) {
        name.to_uppercase()
    } else {
        name.to_string()
    }
}

fn overlay_write(name: &str, value: Option<String>) {
    let mut guard = OVERLAY.write().unwrap_or_else(PoisonError::into_inner);
    guard.insert(overlay_name(name), value);
}

/// Reads a variable, seeing the changes of the program.
fn variable(name: &str) -> Option<String> {
    match overlay_read(|changes| changes.get(&overlay_name(name)).cloned()) {
        Some(changed) => changed,
        None => std::env::var(name).ok(),
    }
}

/// Names of all variables: the real ones in order, then the ones that the program added.
fn variable_names() -> Vec<String> {
    let mut names: Vec<String> = std::env::vars_os()
        .filter_map(|(name, _)| name.into_string().ok())
        .map(|name| overlay_name(&name))
        .collect();
    overlay_read(|changes| {
        names.retain(|name| changes.get(name).is_none_or(Option::is_some));
        let mut added: Vec<&String> = changes
            .iter()
            .filter(|(name, value)| value.is_some() && !names.contains(name))
            .map(|(name, _)| name)
            .collect();
        added.sort();
        names.extend(added.into_iter().cloned());
    });
    names
}

fn string(value: &Value) -> Result<String> {
    match value {
        Value::Str(text) => Ok(text.to_string()),
        other => Err(type_error(format!(
            "str expected, not {}",
            other.type_name()
        ))),
    }
}

/// Full path without `.` and `..`, which does not have to exist.
fn absolute(path: &str) -> Result<String> {
    let here = std::env::current_dir().map_err(|error| crate::error::io_error(".", &error))?;
    let mut full = PathBuf::new();
    for part in here.join(path).components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                full.pop();
            }
            part => full.push(part),
        }
    }
    Ok(full.to_string_lossy().into_owned())
}

/// Module `_os`, which `os` builds on.
pub static OS: &[Native] = natives! {
    "get"("name") 1 |_, args| {
        Ok(variable(&string(&args[0])?).map_or(Value::None, Value::str))
    };
    "put"("name", "value") 2 |_, args| {
        let name = string(&args[0])?;
        let value = string(&args[1])?;
        if name.is_empty() || name.contains(['=', '\0']) || value.contains('\0') {
            return Err(crate::error::value_error("illegal environment variable name"));
        }
        overlay_write(&name, Some(value));
        Ok(Value::None)
    };
    "remove"("name") 1 |_, args| {
        overlay_write(&string(&args[0])?, None);
        Ok(Value::None)
    };
    "names"() 0 |_, _| Ok(Value::list(variable_names().into_iter().map(Value::str).collect()));
    "is_absolute"("path") 1 |_, args| {
        Ok(Value::Bool(Path::new(&string(&args[0])?).is_absolute()))
    };
    "absolute"("path") 1 |_, args| absolute(&string(&args[0])?).map(Value::str);
    "getpid"() 0 |_, _| Ok(Value::Int(i64::from(std::process::id())));
    "getcwd"() 0 |_, _| {
        std::env::current_dir()
            .map(|path| Value::str(path.to_string_lossy().into_owned()))
            .map_err(|error| crate::error::io_error(".", &error))
    };
    "cpu_count"() 0 |_, _| {
        Ok(std::thread::available_parallelism()
            .map_or(Value::None, |count| Value::Int(i64::try_from(count.get()).unwrap_or(i64::MAX))))
    };
};

/// Constants of module `_os`.
pub fn os_constants() -> Vec<(&'static str, Value)> {
    let (name, sep, linesep) = if cfg!(windows) {
        ("nt", "\\", "\r\n")
    } else {
        ("posix", "/", "\n")
    };
    vec![
        ("name", Value::str(name)),
        ("sep", Value::str(sep)),
        ("linesep", Value::str(linesep)),
    ]
}
