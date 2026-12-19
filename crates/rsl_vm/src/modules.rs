//! Program output, native modules, and `import`.

use std::cell::OnceCell;
use std::collections::HashMap;
use std::fs;
use std::io::{BufWriter, IsTerminal, Stdout, Write};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use num_bigint::BigInt;
use num_integer::Integer;
use rsl_compiler::{Mode, compile_source_in};
use rsl_diagnostics::SourceFile;
use rsl_types::TypeEnv;

use crate::builtins::{given, integer, natives, option, text};
use crate::error::{Result, raise, type_error, value_error};
use crate::http::{self, Pending};
use crate::interp::Vm;
use crate::json::{self, Style};
use crate::number::{Number, float_to_int};
use crate::task;
use crate::value::{ModuleKind, ModuleObject, Native, Value};

/// Destination of `print`.
pub enum Output {
    /// Text kept for the caller.
    Capture(String),
    /// Buffered standard output, flushed at once when a person is watching.
    Stdout(BufWriter<Stdout>, bool),
}

impl Output {
    /// Creates standard output.
    pub fn stdout() -> Self {
        let stdout = std::io::stdout();
        let interactive = stdout.is_terminal();
        Self::Stdout(BufWriter::new(stdout), interactive)
    }

    /// Writes text.
    pub fn write(&mut self, text: &str) {
        match self {
            Self::Capture(out) => out.push_str(text),
            Self::Stdout(out, interactive) => {
                // A closed pipe is not an error of the program.
                let _ = out.write_all(text.as_bytes());
                if *interactive {
                    let _ = out.flush();
                }
            }
        }
    }

    /// Makes written text visible.
    pub fn flush(&mut self) {
        if let Self::Stdout(out, _) = self
            && !out.buffer().is_empty()
        {
            let _ = out.flush();
        }
    }
}

/// Modules written in the language and shipped with the interpreter.
static EMBEDDED: &[(&str, &str)] = &[("web", include_str!("web.rspy"))];

fn native_module(name: &str) -> Option<Value> {
    let (tables, constants): (Vec<&'static [Native]>, Vec<(&'static str, Value)>) = match name {
        "math" => (
            vec![MATH],
            vec![
                ("pi", Value::Float(std::f64::consts::PI)),
                ("e", Value::Float(std::f64::consts::E)),
                ("tau", Value::Float(std::f64::consts::TAU)),
                ("inf", Value::Float(f64::INFINITY)),
                ("nan", Value::Float(f64::NAN)),
            ],
        ),
        "json" => (vec![JSON], Vec::new()),
        "time" => (vec![TIME], Vec::new()),
        "os" => (vec![OS], Vec::new()),
        "fs" => (vec![FS], Vec::new()),
        "http" => (vec![http::FUNCTIONS], Vec::new()),
        "task" => (
            vec![task::FUNCTIONS],
            vec![("together", Value::Native(&task::TOGETHER))],
        ),
        _ => return None,
    };
    let mut items: HashMap<&'static str, Value> = constants.into_iter().collect();
    for native in tables.into_iter().flatten() {
        items.insert(native.name, Value::Native(native));
    }
    Some(Value::Module(Rc::new(ModuleObject {
        name: name.to_string(),
        kind: ModuleKind::Native(items),
    })))
}

impl Vm {
    /// Imports a module, running it the first time.
    pub fn import(&mut self, name: &str) -> Result {
        if let Some(module) = self.modules.get(name) {
            return Ok(module.clone());
        }
        if let Some(mut module) = native_module(name) {
            if name == "http"
                && let Value::Module(object) = &mut module
                && let Some(object) = Rc::get_mut(object)
                && let ModuleKind::Native(items) = &mut object.kind
                && let Some(class) = self.exceptions.get("HttpError")
            {
                items.insert("HttpError", Value::Class(Rc::clone(class)));
            }
            self.modules.insert(name.to_string(), module.clone());
            return Ok(module);
        }
        let embedded = EMBEDDED.iter().find(|(known, _)| *known == name);
        let source = if let Some((_, source)) = embedded {
            SourceFile::new(format!("<{name}>"), *source)
        } else {
            let path = self
                .find_module(name)
                .ok_or_else(|| raise("ImportError", format!("no module named `{name}`")))?;
            let text = fs::read_to_string(&path).map_err(|error| {
                raise(
                    "ImportError",
                    format!("cannot read module `{name}`: {error}"),
                )
            })?;
            SourceFile::new(path.display().to_string(), text)
        };
        let source = Arc::new(source);
        let compiled = compile_source_in(&source, &TypeEnv::default(), Mode::Script);
        let Some(chunk) = compiled.module else {
            let detail =
                compiled
                    .diagnostics
                    .diagnostics()
                    .first()
                    .map_or_else(String::new, |diagnostic| {
                        let start = diagnostic.span.range().start.min(source.source.len());
                        let line = source.source[..start].matches('\n').count() + 1;
                        format!(": {} ({}:{line})", diagnostic.message, source.name)
                    });
            return Err(raise(
                "ImportError",
                format!("module `{name}` failed to compile{detail}"),
            ));
        };
        let namespace = self.add_namespace();
        let module = Self::user_module(name, namespace);
        // The module is visible while it runs, so that modules can import each other.
        self.modules.insert(name.to_string(), module.clone());
        if let Err(raised) = self.run_module(&chunk, namespace) {
            self.modules.remove(name);
            return Err(raised);
        }
        Ok(module)
    }

    fn find_module(&self, name: &str) -> Option<PathBuf> {
        let relative = format!("{}.rspy", name.replace('.', "/"));
        self.search_paths
            .iter()
            .map(|root| root.join(&relative))
            .find(|path| path.is_file())
    }
}

// Native modules --------------------------------------------------------------------------------

fn number(value: &Value, what: &str) -> Result<f64> {
    match value.number() {
        Some(number) => number.to_f64(),
        None => Err(type_error(format!(
            "{what} expects a number, found `{}`",
            value.type_name()
        ))),
    }
}

/// Applies a float function and rejects results outside its domain.
fn real(args: &[Value], what: &str, function: fn(f64) -> f64) -> Result {
    let value = number(&args[0], what)?;
    let result = function(value);
    let undefined = result.is_nan() && !value.is_nan();
    let unbounded = result.is_infinite() && value.is_finite();
    if undefined || unbounded {
        return Err(value_error(format!("{what} domain error")));
    }
    Ok(Value::Float(result))
}

fn whole(args: &[Value], what: &str, function: fn(f64) -> f64) -> Result {
    match args[0].number() {
        Some(Number::Float(value)) => float_to_int(function(value)),
        Some(_) => Ok(args[0].clone()),
        None => number(&args[0], what).map(Value::Float),
    }
}

static MATH: &[Native] = natives! {
    "acos"("x") 1 |_, args| real(args, "acos()", f64::acos);
    "asin"("x") 1 |_, args| real(args, "asin()", f64::asin);
    "atan"("x") 1 |_, args| real(args, "atan()", f64::atan);
    "atan2"("y", "x") 2 |_, args| {
        Ok(Value::Float(number(&args[0], "atan2()")?.atan2(number(&args[1], "atan2()")?)))
    };
    "ceil"("x") 1 |_, args| whole(args, "ceil()", f64::ceil);
    "cos"("x") 1 |_, args| real(args, "cos()", f64::cos);
    "degrees"("x") 1 |_, args| real(args, "degrees()", f64::to_degrees);
    "exp"("x") 1 |_, args| real(args, "exp()", f64::exp);
    "fabs"("x") 1 |_, args| real(args, "fabs()", f64::abs);
    "floor"("x") 1 |_, args| whole(args, "floor()", f64::floor);
    "gcd"("a", "b") 2 |_, args| {
        let a = BigInt::from(integer(&args[0], "gcd()")?);
        Ok(Value::big(a.gcd(&integer(&args[1], "gcd()")?.into())))
    };
    "hypot"("x", "y") 2 |_, args| {
        Ok(Value::Float(number(&args[0], "hypot()")?.hypot(number(&args[1], "hypot()")?)))
    };
    "isinf"("x") 1 |_, args| Ok(Value::Bool(number(&args[0], "isinf()")?.is_infinite()));
    "isnan"("x") 1 |_, args| Ok(Value::Bool(number(&args[0], "isnan()")?.is_nan()));
    "log"("x", "base") 1 |_, args| {
        let Value::Float(value) = real(args, "log()", f64::ln)? else {
            return Ok(Value::None);
        };
        let Some(base) = given(args, 1) else {
            return Ok(Value::Float(value));
        };
        let base = number(base, "log()")?.ln();
        if base == 0.0 || !base.is_finite() {
            return Err(value_error("log() domain error"));
        }
        Ok(Value::Float(value / base))
    };
    "log10"("x") 1 |_, args| real(args, "log10()", f64::log10);
    "log2"("x") 1 |_, args| real(args, "log2()", f64::log2);
    "radians"("x") 1 |_, args| real(args, "radians()", f64::to_radians);
    "sin"("x") 1 |_, args| real(args, "sin()", f64::sin);
    "sqrt"("x") 1 |_, args| real(args, "sqrt()", f64::sqrt);
    "tan"("x") 1 |_, args| real(args, "tan()", f64::tan);
    "trunc"("x") 1 |_, args| whole(args, "trunc()", f64::trunc);
};

static JSON: &[Native] = natives! {
    "dumps"("value", "indent") 1 |_, args| {
        let style = match option(args, 1) {
            None => Style::Spaced,
            Some(indent) => {
                let indent = integer(indent, "dumps()")?;
                Style::Indented(usize::try_from(indent.clamp(0, 16)).unwrap_or(0))
            }
        };
        json::encode(&args[0], style).map(Value::str)
    };
    "loads"("text") 1 |_, args| json::decode(&text(&args[0], "loads()")?);
};

thread_local! {
    static STARTED: OnceCell<Instant> = const { OnceCell::new() };
}

static TIME: &[Native] = natives! {
    "perf_counter"() 0 |_, _| {
        let started = STARTED.with(|cell| *cell.get_or_init(Instant::now));
        Ok(Value::Float(started.elapsed().as_secs_f64()))
    };
    "sleep"("seconds") 1 |vm, args| {
        let seconds = number(&args[0], "sleep()")?;
        let duration = Duration::try_from_secs_f64(seconds)
            .map_err(|_| value_error("sleep() expects a non-negative number"))?;
        vm.pending(Pending::Sleep(duration))
    };
    "time"() 0 |_, _| {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        Ok(Value::Float(now.as_secs_f64()))
    };
};

static OS: &[Native] = natives! {
    "getenv"("name", "default") 1 |_, args| {
        let found = std::env::var(&**text(&args[0], "getenv()")?).ok().map(Value::str);
        Ok(found.unwrap_or_else(|| given(args, 1).cloned().unwrap_or(Value::None)))
    };
};

fn path_error(path: &str, error: &std::io::Error) -> Box<crate::error::Raise> {
    raise("OSError", format!("{path}: {error}"))
}

static FS: &[Native] = natives! {
    "exists"("path") 1 |_, args| {
        Ok(Value::Bool(fs::exists(&**text(&args[0], "exists()")?).unwrap_or(false)))
    };
    "read"("path") 1 |_, args| {
        let path = text(&args[0], "read()")?;
        fs::read_to_string(&**path)
            .map(Value::str)
            .map_err(|error| path_error(&path, &error))
    };
    "write"("path", "text") 2 |_, args| {
        let path = text(&args[0], "write()")?;
        fs::write(&**path, text(&args[1], "write()")?.as_bytes())
            .map(|()| Value::None)
            .map_err(|error| path_error(&path, &error))
    };
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_native_modules() {
        for name in ["math", "json", "time", "os", "fs", "http", "task"] {
            assert!(native_module(name).is_some(), "{name}");
        }
        assert!(native_module("missing").is_none());
    }
}
