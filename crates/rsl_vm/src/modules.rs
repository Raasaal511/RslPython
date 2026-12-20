//! Program output, native modules, and `import`.

use std::cell::OnceCell;
use std::collections::HashMap;
use std::io::{BufWriter, IsTerminal, Stdout, Write};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use num_bigint::BigInt;
use num_integer::Integer;
use rsl_bytecode::Chunk;
use rsl_compiler::{Mode, compile_source_in};
use rsl_diagnostics::SourceFile;
use rsl_types::{Found, Project, TypeEnv, find_module};

use crate::builtins::{given, integer, natives, option, text};
use crate::bytes;
use crate::crypto;
use crate::datetime;
use crate::error::{Raise, Result, raise, type_error, value_error};
use crate::files;
use crate::http::{self, Pending};
use crate::interp::Vm;
use crate::json::{self, Style};
use crate::logging;
use crate::number::{Number, float_to_int};
use crate::ops::check_field;
use crate::postgres;
use crate::random;
use crate::regex;
use crate::sewn;
use crate::shape;
use crate::system;
use crate::task;
use crate::value::{BuiltinType, Class, DataField, ModuleKind, ModuleObject, Native, Sym, Value};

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
static EMBEDDED: &[(&str, &str)] = &[
    ("dataclasses", include_str!("dataclasses.rspy")),
    ("dotenv", include_str!("dotenv.rspy")),
    ("logging", include_str!("logging.rspy")),
    ("os", include_str!("os.rspy")),
    ("os.path", include_str!("os_path.rspy")),
    ("random", include_str!("random.rspy")),
    ("secrets", include_str!("secrets.rspy")),
    ("sewn", include_str!("sewn.rspy")),
    ("testing", include_str!("testing.rspy")),
    ("uuid", include_str!("uuid.rspy")),
    ("web", include_str!("web.rspy")),
];

/// Types that a module gives for annotations and `isinstance`.
fn types(kinds: &[BuiltinType]) -> Vec<(&'static str, Value)> {
    kinds
        .iter()
        .map(|kind| (kind.name(), Value::Type(*kind)))
        .collect()
}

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
        "_dataclasses" => (vec![DATACLASSES], Vec::new()),
        "_logging" => (vec![logging::FUNCTIONS], Vec::new()),
        "_random" => (vec![random::FUNCTIONS], Vec::new()),
        "_crypto" => (vec![crypto::SECRETS], Vec::new()),
        "_sewn" => (vec![sewn::FUNCTIONS], Vec::new()),
        "hashlib" => (vec![crypto::HASHLIB], crypto::hashlib_constants()),
        "hmac" => (vec![crypto::HMAC], Vec::new()),
        "time" => (vec![TIME], Vec::new()),
        "base64" => (vec![bytes::BASE64], Vec::new()),
        "datetime" => (Vec::new(), datetime::constants()),
        "zoneinfo" => (
            Vec::new(),
            vec![("ZoneInfo", Value::Type(BuiltinType::ZoneInfo))],
        ),
        "sys" => (vec![system::SYS], system::constants()),
        "_os" => (vec![system::OS], system::os_constants()),
        "fs" => (vec![files::FUNCTIONS], Vec::new()),
        "http" => (
            vec![http::FUNCTIONS],
            types(&[
                BuiltinType::Client,
                BuiltinType::Request,
                BuiltinType::Response,
            ]),
        ),
        "postgres" => (
            vec![postgres::FUNCTIONS],
            types(&[BuiltinType::Pool, BuiltinType::Transaction]),
        ),
        "re" => (vec![regex::FUNCTIONS], regex::constants()),
        "task" => (
            vec![task::FUNCTIONS],
            vec![("together", Value::Native(&task::TOGETHER))],
        ),
        _ => return None,
    };
    let mut items: HashMap<&'static str, Value> = constants.into_iter().collect();
    for native in tables.into_iter().flatten() {
        // `http.Client` is a type that calls the function of the same name.
        items.entry(native.name).or_insert(Value::Native(native));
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
            let errors: &[&'static str] = match name {
                "http" => &["HttpError"],
                "postgres" => &["PostgresError"],
                "re" => &["PatternError"],
                _ => &[],
            };
            if let Value::Module(object) = &mut module
                && let Some(object) = Rc::get_mut(object)
                && let ModuleKind::Native(items) = &mut object.kind
            {
                for error in errors {
                    if let Some(class) = self.exceptions.get(error) {
                        items.insert(error, Value::Class(Rc::clone(class)));
                    }
                }
                // `re.error` is the old name of the same class.
                if let Some(class) = self.exceptions.get("PatternError").filter(|_| name == "re") {
                    items.insert("error", Value::Class(Rc::clone(class)));
                }
            }
            self.modules.insert(name.to_string(), module.clone());
            return Ok(module);
        }
        if let Some((_, source)) = EMBEDDED.iter().find(|(known, _)| *known == name) {
            let source = SourceFile::new(format!("<{name}>"), *source);
            return self.load_module(name, "", Some(source));
        }
        // `import app.users` runs `app` first, and `app` then holds `users`.
        let parent = match name.rsplit_once('.') {
            Some((parent, child)) => match self.import(parent)? {
                Value::Module(module) if let ModuleKind::User(namespace) = module.kind => {
                    Some((namespace, child))
                }
                _ => return Err(no_module(name)),
            },
            None => None,
        };
        // The package may have imported the module while it ran.
        if let Some(module) = self.modules.get(name) {
            return Ok(module.clone());
        }
        let module = match find_module(&self.search_paths, name).ok_or_else(|| no_module(name))? {
            Found::File(path, is_package) => {
                let source = SourceFile::read(&path).map_err(|error| {
                    raise(
                        "ImportError",
                        format!("cannot read module `{name}`: {error}"),
                    )
                })?;
                let around = name.rsplit_once('.').map_or("", |(parent, _)| parent);
                let package = if is_package { name } else { around };
                self.load_module(name, package, Some(source))?
            }
            Found::Directory => self.load_module(name, name, None)?,
        };
        if let Some((namespace, child)) = parent {
            self.set_global(namespace, child, module.clone());
        }
        Ok(module)
    }

    /// Runs a module for the first time. A directory without `__init__.rspy` has no source.
    fn load_module(&mut self, name: &str, package: &str, source: Option<SourceFile>) -> Result {
        let chunk = source
            .map(|source| {
                let env = self.type_env(package, &source.name);
                compile_module(name, source, &env)
            })
            .transpose()?;
        let namespace = self.add_namespace(name, package);
        let module = Self::user_module(name, namespace);
        // The module is visible while it runs, so that modules can import each other.
        self.modules.insert(name.to_string(), module.clone());
        if let Some(chunk) = chunk
            && let Err(raised) = self.run_module(&chunk, namespace)
        {
            self.modules.remove(name);
            return Err(raised);
        }
        Ok(module)
    }

    /// Runs `from module import name` inside the module that owns `namespace`.
    pub fn import_from(&mut self, namespace: usize, module: &str, name: Sym) -> Result {
        let module = self.absolute_module(namespace, module)?;
        let object = self.import(&module)?;
        if let Ok(value) = self.get_attr(&object, name) {
            return Ok(value);
        }
        let full = format!("{module}.{}", name.as_str());
        let is_user = matches!(
            &object,
            Value::Module(module) if matches!(module.kind, ModuleKind::User(_))
        );
        if is_user
            && (self.modules.contains_key(&full)
                || find_module(&self.search_paths, &full).is_some())
        {
            return self.import(&full);
        }
        Err(raise(
            "ImportError",
            format!("cannot import name `{}` from `{module}`", name.as_str()),
        ))
    }

    /// Replaces the leading dots of a relative import with the package they mean.
    fn absolute_module(&self, namespace: usize, module: &str) -> Result<String> {
        let package = self.namespaces[namespace].package.as_str();
        rsl_types::absolute_module(package, module)
            .ok_or_else(|| raise("ImportError", format!("`{module}` leads outside a package")))
    }

    /// Creates a type environment that knows the files a program can import.
    ///
    /// Relative imports start from `package`, which is empty for a program.
    pub fn type_env(&mut self, package: &str, file: &str) -> TypeEnv {
        let known = self.project.take();
        let known = known.filter(|project| project.roots() == self.search_paths);
        let project =
            known.unwrap_or_else(|| Rc::new(Project::new(self.search_paths.clone(), is_builtin)));
        self.project = Some(Rc::clone(&project));
        TypeEnv::of_project(project, package, Path::new(file))
    }
}

/// Returns true for modules of the interpreter, which come before files of the same name.
#[must_use]
pub fn is_builtin(name: &str) -> bool {
    EMBEDDED.iter().any(|(known, _)| *known == name) || native_module(name).is_some()
}

fn no_module(name: &str) -> Box<Raise> {
    raise("ImportError", format!("no module named `{name}`"))
}

/// Compiles the source of a module.
fn compile_module(name: &str, source: SourceFile, env: &TypeEnv) -> Result<Arc<Chunk>> {
    let source = Arc::new(source);
    let compiled = compile_source_in(&source, env, Mode::Module);
    if let Some(chunk) = compiled.module {
        return Ok(chunk);
    }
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
    Err(raise(
        "ImportError",
        format!("module `{name}` failed to compile{detail}"),
    ))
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

/// Reads a duration in seconds.
pub fn seconds(value: &Value, what: &str) -> Result<Duration> {
    Duration::try_from_secs_f64(number(value, what)?)
        .map_err(|_| value_error(format!("{what} expects a non-negative number")))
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

fn class_of(value: &Value) -> Result<&Rc<Class>> {
    match value {
        Value::Class(class) => Ok(class),
        value => Err(type_error(format!(
            "dataclass() expects a class, found `{}`",
            value.type_name()
        ))),
    }
}

/// What `dataclasses.rspy` cannot do in the language itself.
static DATACLASSES: &[Native] = natives! {
    "ancestors"("cls") 1 |_, args| {
        let ancestors = class_of(&args[0])?.ancestors.iter().cloned();
        Ok(Value::list(ancestors.map(Value::Class).collect()))
    };
    "compile"("title", "source", "name") 3 |vm, args| {
        let title = text(&args[0], "compile()")?;
        let source = SourceFile::new(&**title, &**text(&args[1], "compile()")?);
        let chunk = compile_module(&title, source, &TypeEnv::default())?;
        let namespace = vm.add_namespace(&title, "");
        vm.run_module(&chunk, namespace)?;
        let module = Vm::user_module(&title, namespace);
        vm.get_attr(&module, Sym::new(&text(&args[2], "compile()")?))
    };
    "declared"("cls") 1 |_, args| {
        let fields = class_of(&args[0])?.fields.borrow();
        let fields = fields.iter().filter(|field| field.in_body);
        Ok(Value::list(fields.map(|field| Value::str(field.name.as_str())).collect()))
    };
    "describe"("cls", "name", "init", "required") 4 |_, args| {
        let field = DataField {
            name: text(&args[1], "describe()")?.to_string(),
            init: args[2].is_truthy(),
            required: args[3].is_truthy(),
        };
        let mut data = class_of(&args[0])?.data.borrow_mut();
        Rc::make_mut(data.get_or_insert_default()).push(field);
        Ok(Value::None)
    };
    "freeze"("cls") 1 |_, args| {
        let class = class_of(&args[0])?;
        class.frozen.set(true);
        class.guarded.set(true);
        Ok(Value::None)
    };
    "member"("cls", "name", "default") 3 |_, args| {
        let name = Sym::new(&text(&args[1], "member()")?);
        let found = class_of(&args[0])?.members.borrow().get(&name).cloned();
        Ok(found.unwrap_or_else(|| args[2].clone()))
    };
    "owns"("cls", "name") 2 |_, args| {
        let name = Sym::new(&text(&args[1], "owns()")?);
        Ok(Value::Bool(class_of(&args[0])?.members.borrow().contains_key(&name)))
    };
    "remove"("cls", "name") 2 |vm, args| {
        vm.remove_member(class_of(&args[0])?, Sym::new(&text(&args[1], "remove()")?));
        Ok(Value::None)
    };
    "store"("object", "name", "value") 3 |vm, args| {
        if let Value::Instance(instance) = &args[0] {
            let name = Sym::new(&text(&args[1], "store()")?);
            check_field(&instance.class, name, &args[2])?;
            vm.add_field(instance, name, args[2].clone());
        }
        Ok(Value::None)
    };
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
    "loads"("text", "type") 1 |vm, args| {
        let value = match &args[0] {
            Value::Bytes(data) => json::decode(bytes::utf8(data)?)?,
            data => json::decode(&text(data, "loads()")?)?,
        };
        match given(args, 1) {
            Some(kind) => shape::convert(vm, value, kind),
            None => Ok(value),
        }
    };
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
        let duration = seconds(&args[0], "sleep()")?;
        vm.pending(Pending::Sleep(duration))
    };
    "time"() 0 |_, _| {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        Ok(Value::Float(now.as_secs_f64()))
    };
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_native_modules() {
        for name in [
            "math", "json", "time", "sys", "_os", "fs", "http", "postgres", "task", "base64",
            "datetime", "zoneinfo", "_sewn", "re",
        ] {
            assert!(native_module(name).is_some(), "{name}");
        }
        assert!(native_module("missing").is_none());
    }
}
