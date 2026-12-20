//! Builtin functions and type constructors.

use std::cmp::Ordering;
use std::rc::Rc;

use num_bigint::{BigInt, Sign};
use rsl_bytecode::BinaryOp;

use crate::datetime;
use crate::dict::{Dict, hash_value};
use crate::error::{Result, raise, type_error, value_error};
use crate::http;
use crate::interp::Vm;
use crate::methods;
use crate::number::{Number, float_to_int};
use crate::ops::type_of;
use crate::postgres;
use crate::value::{
    BuiltinType, Class, Descriptor, DescriptorKind, Iter, Native, Range, Sym, SymMap, Value,
};

/// Declares a table of native functions.
macro_rules! natives {
    ($($name:literal($($param:literal),*) $required:literal $function:expr;)*) => {
        &[$(crate::value::Native {
            name: $name,
            params: &[$($param),*],
            required: $required,
            variadic: false,
            function: $function,
        }),*]
    };
}
pub(crate) use natives;

static FUNCTIONS: &[Native] = natives! {
    "abs"("x") 1 |vm, args| vm.absolute(&args[0]);
    "all"("iterable") 1 |vm, args| vm.any_match(&args[0], false).map(|found| Value::Bool(!found));
    "any"("iterable") 1 |vm, args| vm.any_match(&args[0], true).map(Value::Bool);
    "ascii"("x") 1 |vm, args| Ok(Value::str(crate::format::ascii(&vm.repr(&args[0])?)));
    "bin"("number") 1 |_, args| in_radix(&args[0], "0b", 2);
    "callable"("x") 1 |_, args| Ok(Value::Bool(is_callable(&args[0])));
    "chr"("code") 1 chr;
    "classmethod"("function") 1 |_, args| Ok(descriptor(DescriptorKind::Class, &args[0]));
    "divmod"("a", "b") 2 divmod;
    "enumerate"("iterable", "start") 1 enumerate;
    "exit"("code") 0 |vm, args| Err(crate::system::exit_error(vm, given(args, 0)));
    "filter"("function", "iterable") 2 filter;
    "format"("value", "spec") 1 |vm, args| {
        let spec = option(args, 1).map(|spec| text(spec, "format()")).transpose()?;
        vm.format(&args[0], false, spec.as_deref().map_or("", |spec| spec)).map(Value::str)
    };
    "getattr"("object", "name", "default") 2 getattr;
    "hasattr"("object", "name") 2 |vm, args| {
        Ok(Value::Bool(getattr(vm, args).is_ok()))
    };
    "hash"("x") 1 |_, args| Ok(Value::Int(hash_value(&args[0])?.cast_signed()));
    "hex"("number") 1 |_, args| in_radix(&args[0], "0x", 16);
    "id"("x") 1 |_, args| Ok(Value::Int(identity(&args[0])));
    "input"("prompt") 0 input;
    "isinstance"("object", "kind") 2 |_, args| {
        is_instance(&args[0], &args[1]).map(Value::Bool)
    };
    "issubclass"("kind", "base") 2 issubclass;
    "iter"("x") 1 |vm, args| vm.get_iter(&args[0]);
    "len"("x") 1 |vm, args| vm.length(&args[0]).map(Value::Int);
    "next"("iterator", "default") 1 next;
    "oct"("number") 1 |_, args| in_radix(&args[0], "0o", 8);
    "open"("file", "mode", "buffering", "encoding", "errors", "newline") 1 crate::stream::open;
    "ord"("char") 1 ord;
    "quit"("code") 0 |vm, args| Err(crate::system::exit_error(vm, given(args, 0)));
    "pow"("base", "exponent", "modulus") 2 pow;
    "property"("function") 1 |_, args| Ok(descriptor(DescriptorKind::Property, &args[0]));
    "repr"("x") 1 |vm, args| vm.repr(&args[0]).map(Value::str);
    "reversed"("sequence") 1 reversed;
    "round"("number", "digits") 1 round;
    "setattr"("object", "name", "value") 3 |vm, args| {
        vm.set_attr(&args[0], Sym::new(&text(&args[1], "setattr()")?), args[2].clone())?;
        Ok(Value::None)
    };
    "sorted"("iterable", "key", "reverse") 1 |vm, args| {
        let items = vm.collect(&args[0])?;
        vm.sort(items, args.get(1), args.get(2)).map(Value::list)
    };
    "staticmethod"("function") 1 |_, args| Ok(descriptor(DescriptorKind::Static, &args[0]));
    "sum"("iterable", "start") 1 sum;
    "super"() 0 |_, _| Err(raise("RuntimeError", "super() must be used directly inside a method"));
};

/// Text of an integer in another base, as `hex`, `oct`, and `bin` give it.
fn in_radix(value: &Value, prefix: &str, radix: u32) -> Result {
    let number = match value.number() {
        Some(Number::Int(number)) => BigInt::from(number),
        Some(Number::Big(number)) => number.as_ref().clone(),
        _ => {
            return Err(type_error(format!(
                "'{}' object cannot be interpreted as an integer",
                value.type_name()
            )));
        }
    };
    let sign = if number.sign() == Sign::Minus {
        "-"
    } else {
        ""
    };
    let digits = number.magnitude().to_str_radix(radix);
    Ok(Value::str(format!("{sign}{prefix}{digits}")))
}

const fn variadic(
    name: &'static str,
    params: &'static [&'static str],
    function: fn(&mut Vm, &[Value]) -> Result,
) -> Native {
    Native {
        name,
        params,
        required: 0,
        variadic: true,
        function,
    }
}

static VARIADIC: &[Native] = &[
    variadic("map", &[], map),
    variadic("max", &["key", "default"], |vm, args| {
        extreme(vm, args, "max", BinaryOp::Gt)
    }),
    variadic("min", &["key", "default"], |vm, args| {
        extreme(vm, args, "min", BinaryOp::Lt)
    }),
    variadic("print", &["sep", "end", "flush", "file"], print),
    variadic("zip", &[], |vm, args| {
        let iterators = args
            .iter()
            .map(|arg| vm.get_iter(arg))
            .collect::<Result<_>>()?;
        Ok(Value::iter(Iter::Zip(iterators)))
    }),
];

static CONSTRUCTORS: &[(BuiltinType, Native)] = &[
    (
        BuiltinType::Bool,
        construct("bool", &["x"], |vm, args| match args.first() {
            Some(value) => vm.truthy(value).map(Value::Bool),
            None => Ok(Value::Bool(false)),
        }),
    ),
    (
        BuiltinType::Bytes,
        construct("bytes", &["source", "encoding"], crate::bytes::construct),
    ),
    (
        BuiltinType::Dict,
        Native {
            variadic: false,
            ..construct("dict", &["items"], dict)
        },
    ),
    (BuiltinType::Float, construct("float", &["x"], float)),
    (BuiltinType::Int, construct("int", &["x", "base"], int)),
    (
        BuiltinType::List,
        construct("list", &["iterable"], |vm, args| {
            args.first()
                .map_or_else(|| Ok(Vec::new()), |value| vm.collect(value))
                .map(Value::list)
        }),
    ),
    (
        BuiltinType::Object,
        construct("object", &[], |vm, _| {
            let class = vm.make_class("object", &[])?;
            vm.call(&Value::Class(class), Vec::new())
        }),
    ),
    (
        BuiltinType::Range,
        construct("range", &["start", "stop", "step"], range),
    ),
    (
        BuiltinType::Set,
        construct("set", &["iterable"], |vm, args| {
            let items = args
                .first()
                .map_or_else(|| Ok(Vec::new()), |value| vm.collect(value))?;
            let mut set = Dict::with_capacity(items.len());
            for item in items {
                set.insert(item, Value::None)?;
            }
            Ok(Value::set(set))
        }),
    ),
    (
        BuiltinType::Str,
        construct("str", &["x"], |vm, args| {
            args.first()
                .map_or_else(|| Ok(String::new()), |value| vm.str(value))
                .map(Value::str)
        }),
    ),
    (
        BuiltinType::Tuple,
        construct("tuple", &["iterable"], |vm, args| {
            args.first()
                .map_or_else(|| Ok(Vec::new()), |value| vm.collect(value))
                .map(Value::tuple)
        }),
    ),
    (
        BuiltinType::Type,
        construct("type", &["x"], |_, args| {
            args.first()
                .map(type_of)
                .ok_or_else(|| type_error("type() takes 1 argument"))
        }),
    ),
];

const fn construct(
    name: &'static str,
    params: &'static [&'static str],
    function: fn(&mut Vm, &[Value]) -> Result,
) -> Native {
    Native {
        name,
        params,
        required: 0,
        variadic: false,
        function,
    }
}

/// `__init__` of classes that do not define one.
pub static INIT: Native = Native {
    name: "__init__",
    params: &[],
    required: 0,
    variadic: true,
    function: |_, args| {
        match args.split_first() {
            Some((Value::Instance(instance), rest)) if instance.class.is_exception => {
                instance.set_field(Sym::new("args"), Value::tuple(rest.to_vec()));
            }
            Some((_, rest)) if !rest.is_empty() => {
                return Err(type_error("__init__() takes no arguments"));
            }
            _ => {}
        }
        Ok(Value::None)
    },
};

/// Adds every builtin to a name table.
pub fn install(names: &mut SymMap<Value>) {
    for native in FUNCTIONS.iter().chain(VARIADIC) {
        names.insert(Sym::new(native.name), Value::Native(native));
    }
    for (kind, native) in CONSTRUCTORS {
        names.insert(Sym::new(native.name), Value::Type(*kind));
    }
}

/// Finds a native function by name, so that workers can share references to it.
pub fn constructor(kind: BuiltinType) -> Option<&'static Native> {
    CONSTRUCTORS
        .iter()
        .find(|(known, _)| *known == kind)
        .map(|(_, native)| native)
        .or_else(|| datetime::constructor(kind))
        .or_else(|| {
            let functions = match kind {
                BuiltinType::Client | BuiltinType::Request => http::FUNCTIONS,
                BuiltinType::Pool => postgres::FUNCTIONS,
                _ => return None,
            };
            functions.iter().find(|native| native.name == kind.name())
        })
}

/// Returns an argument unless it was omitted.
pub fn given(args: &[Value], index: usize) -> Option<&Value> {
    args.get(index)
        .filter(|value| !matches!(value, Value::Undef))
}

/// Returns an argument unless it was omitted or `None`.
pub fn option(args: &[Value], index: usize) -> Option<&Value> {
    given(args, index).filter(|value| !matches!(value, Value::None))
}

/// Reads a string argument.
pub fn text(value: &Value, what: &str) -> Result<Rc<crate::value::Str>> {
    match value {
        Value::Str(text) => Ok(Rc::clone(text)),
        other => Err(type_error(format!(
            "{what} expects str, found `{}`",
            other.type_name()
        ))),
    }
}

/// Reads an integer argument.
pub fn integer(value: &Value, what: &str) -> Result<i64> {
    match value.number() {
        Some(Number::Int(number)) => Ok(number),
        _ => Err(type_error(format!(
            "{what} expects int, found `{}`",
            value.type_name()
        ))),
    }
}

fn descriptor(kind: DescriptorKind, function: &Value) -> Value {
    Value::Descriptor(Rc::new(Descriptor {
        kind,
        function: function.clone(),
    }))
}

fn is_callable(value: &Value) -> bool {
    match value {
        Value::Function(_)
        | Value::Native(_)
        | Value::Method(_)
        | Value::Type(_)
        | Value::Class(_) => true,
        Value::Instance(instance) => instance.class.lookup("__call__").is_some(),
        _ => false,
    }
}

fn identity(value: &Value) -> i64 {
    let address = match value {
        Value::List(value) => Rc::as_ptr(value).addr(),
        Value::Dict(value) | Value::Set(value) => Rc::as_ptr(value).addr(),
        Value::Tuple(value) => Rc::as_ptr(value).addr(),
        Value::Str(value) => Rc::as_ptr(value).addr(),
        Value::Bytes(value) => Rc::as_ptr(value).addr(),
        Value::Moment(value) => Rc::as_ptr(value).addr(),
        Value::Function(value) => Rc::as_ptr(value).addr(),
        Value::Instance(value) => Rc::as_ptr(value).addr(),
        Value::Class(value) => Rc::as_ptr(value).addr(),
        Value::Int(value) => return *value,
        _ => 0,
    };
    i64::try_from(address).unwrap_or(0)
}

fn chr(_: &mut Vm, args: &[Value]) -> Result {
    u32::try_from(integer(&args[0], "chr()")?)
        .ok()
        .and_then(char::from_u32)
        .map(Value::str)
        .ok_or_else(|| value_error("chr() argument is not a valid character code"))
}

fn ord(_: &mut Vm, args: &[Value]) -> Result {
    let text = text(&args[0], "ord()")?;
    let mut chars = text.chars();
    match (chars.next(), chars.next()) {
        (Some(ch), None) => Ok(Value::Int(i64::from(u32::from(ch)))),
        _ => Err(type_error("ord() expects a string of one character")),
    }
}

fn divmod(vm: &mut Vm, args: &[Value]) -> Result {
    let quotient = vm.binary(BinaryOp::FloorDiv, &args[0], &args[1])?;
    let remainder = vm.binary(BinaryOp::Mod, &args[0], &args[1])?;
    Ok(Value::tuple(vec![quotient, remainder]))
}

fn enumerate(vm: &mut Vm, args: &[Value]) -> Result {
    let start = given(args, 1).map_or(Ok(0), |start| integer(start, "enumerate()"))?;
    let iterator = vm.get_iter(&args[0])?;
    Ok(Value::iter(Iter::Enumerate(iterator, start)))
}

fn filter(vm: &mut Vm, args: &[Value]) -> Result {
    let iterator = vm.get_iter(&args[1])?;
    Ok(Value::iter(Iter::Filter(args[0].clone(), iterator)))
}

fn map(vm: &mut Vm, args: &[Value]) -> Result {
    let Some((function, iterables)) = args.split_first().filter(|(_, rest)| !rest.is_empty())
    else {
        return Err(type_error(
            "map() takes a function and at least one iterable",
        ));
    };
    let iterators = iterables
        .iter()
        .map(|arg| vm.get_iter(arg))
        .collect::<Result<_>>()?;
    Ok(Value::iter(Iter::Map(function.clone(), iterators)))
}

fn getattr(vm: &mut Vm, args: &[Value]) -> Result {
    let name = text(&args[1], "getattr()")?;
    let found = vm.get_attr(&args[0], Sym::new(&name));
    match (found, given(args, 2)) {
        (Err(_), Some(default)) => Ok(default.clone()),
        (found, _) => found,
    }
}

fn input(vm: &mut Vm, args: &[Value]) -> Result {
    if let Some(prompt) = given(args, 0) {
        let prompt = vm.str(prompt)?;
        vm.output.write(&prompt);
    }
    vm.output.flush();
    let mut line = String::new();
    let read = std::io::stdin()
        .read_line(&mut line)
        .map_err(|error| raise("OSError", error.to_string()))?;
    if read == 0 {
        return Err(raise("RuntimeError", "input() reached the end of input"));
    }
    Ok(Value::str(line.trim_end_matches(['\n', '\r'])))
}

/// Implements `isinstance`. Type names are accepted as strings too.
pub fn is_instance(value: &Value, kind: &Value) -> Result<bool> {
    Ok(match kind {
        Value::Type(kind) => value.builtin_type().is_a(*kind),
        Value::Class(class) => match value {
            Value::Instance(instance) => instance.class.inherits(class),
            _ => false,
        },
        Value::Tuple(kinds) => {
            for kind in kinds.iter() {
                if is_instance(value, kind)? {
                    return Ok(true);
                }
            }
            false
        }
        Value::None => matches!(value, Value::None),
        Value::Generic(generic) if generic.base.is_none() => {
            for kind in &generic.args {
                if is_instance(value, kind)? {
                    return Ok(true);
                }
            }
            false
        }
        Value::Str(name) => value.type_name() == ***name,
        _ => {
            return Err(type_error(
                "isinstance() arg 2 must be a class, a type name, or a tuple of them",
            ));
        }
    })
}

fn issubclass(_: &mut Vm, args: &[Value]) -> Result {
    let inherits = |class: &Rc<Class>, base: &Value| match base {
        Value::Class(base) => Ok(class.inherits(base)),
        Value::Type(BuiltinType::Object) => Ok(true),
        Value::Type(_) => Ok(false),
        _ => Err(type_error("issubclass() arg 2 must be a class")),
    };
    match &args[0] {
        Value::Class(class) => inherits(class, &args[1]).map(Value::Bool),
        Value::Type(kind) => Ok(Value::Bool(match &args[1] {
            Value::Type(base) => kind.is_a(*base),
            _ => false,
        })),
        _ => Err(type_error("issubclass() arg 1 must be a class")),
    }
}

fn next(vm: &mut Vm, args: &[Value]) -> Result {
    let item = match &args[0] {
        Value::Iter(iterator) => vm.next(iterator)?,
        object => {
            let result = vm.call_method(object, "__next__", Vec::new());
            match (result, given(args, 1)) {
                (Err(_), Some(default)) => return Ok(default.clone()),
                (result, _) => return result,
            }
        }
    };
    item.or_else(|| given(args, 1).cloned())
        .ok_or_else(|| raise("StopIteration", ""))
}

fn pow(vm: &mut Vm, args: &[Value]) -> Result {
    let Some(modulus) = option(args, 2) else {
        return vm.binary(BinaryOp::Pow, &args[0], &args[1]);
    };
    let big = |value: &Value| match value.number() {
        Some(Number::Int(number)) => Ok(BigInt::from(number)),
        Some(Number::Big(number)) => Ok(number.into_owned()),
        _ => Err(type_error("pow() with a modulus expects integers")),
    };
    let (base, exponent, modulus) = (big(&args[0])?, big(&args[1])?, big(modulus)?);
    if exponent < BigInt::from(0) || modulus == BigInt::from(0) {
        return Err(value_error(
            "pow() with a modulus expects a non-negative exponent and a non-zero modulus",
        ));
    }
    Ok(Value::big(base.modpow(&exponent, &modulus)))
}

fn reversed(vm: &mut Vm, args: &[Value]) -> Result {
    if let Value::Range(range) = &args[0] {
        let count = range.len();
        return Ok(Value::iter(Iter::Range {
            next: range.start + (count - 1).max(0) * range.step,
            remaining: count,
            step: -range.step,
        }));
    }
    let mut items = vm.collect(&args[0])?;
    items.reverse();
    Ok(Value::iter(Iter::Tuple(Rc::new(items), 0)))
}

fn round(vm: &mut Vm, args: &[Value]) -> Result {
    let digits = option(args, 1)
        .map(|digits| integer(digits, "round()"))
        .transpose()?;
    let number = match args[0].number() {
        Some(Number::Float(number)) => number,
        Some(_) => {
            let Some(digits) = digits.filter(|digits| *digits < 0) else {
                return vm.unary(rsl_bytecode::UnaryOp::Plus, &args[0]);
            };
            return round_tens(vm, &args[0], digits.unsigned_abs());
        }
        None => {
            return Err(type_error(format!(
                "round() expects a number, found `{}`",
                args[0].type_name()
            )));
        }
    };
    let Some(digits) = digits else {
        return float_to_int(number.round_ties_even());
    };
    if !number.is_finite() || digits > 300 {
        return Ok(Value::Float(number));
    }
    if let Ok(digits) = usize::try_from(digits) {
        // Formatting rounds the exact binary value, as Python does.
        let text = format!("{number:.digits$}");
        return Ok(Value::Float(text.parse().unwrap_or(number)));
    }
    let scale = 10_f64.powi(i32::try_from(-digits).unwrap_or(i32::MAX));
    Ok(Value::Float((number / scale).round_ties_even() * scale))
}

/// Rounds an integer to tens, hundreds, and so on, with ties to even.
fn round_tens(vm: &mut Vm, value: &Value, digits: u64) -> Result {
    if digits > 1000 {
        return Ok(Value::Int(0));
    }
    let digits = Value::Int(digits.cast_signed());
    let unit = vm.binary(BinaryOp::Pow, &Value::Int(10), &digits)?;
    let quotient = vm.binary(BinaryOp::FloorDiv, value, &unit)?;
    let remainder = vm.binary(BinaryOp::Mod, value, &unit)?;
    let double = vm.binary(BinaryOp::Mul, &remainder, &Value::Int(2))?;
    let odd = vm.binary(BinaryOp::Mod, &quotient, &Value::Int(2))?;
    let up = vm.compare(BinaryOp::Gt, &double, &unit)?
        || (vm.equal(&double, &unit)? && vm.truthy(&odd)?);
    let quotient = vm.binary(BinaryOp::Add, &quotient, &Value::Int(i64::from(up)))?;
    vm.binary(BinaryOp::Mul, &quotient, &unit)
}

fn sum(vm: &mut Vm, args: &[Value]) -> Result {
    let mut total = given(args, 1).cloned().unwrap_or(Value::Int(0));
    if matches!(total, Value::Str(_)) {
        return Err(type_error("sum() cannot add strings, use \"\".join()"));
    }
    let iterator = vm.iterator(&args[0])?;
    // Rounding error of a float total, added back at the end as CPython does.
    let mut lost = 0.0;
    while let Some(item) = vm.next(&iterator)? {
        let added = match (&total, &item) {
            (Value::Int(a), Value::Int(b)) if let Some(sum) = a.checked_add(*b) => {
                total = Value::Int(sum);
                continue;
            }
            (Value::Float(_), Value::Float(b)) => Some(*b),
            (Value::Float(_), Value::Int(b)) => Some(*b as f64),
            _ => None,
        };
        if let (Value::Float(a), Some(b)) = (&total, added) {
            let sum = a + b;
            lost += if a.abs() >= b.abs() {
                (a - sum) + b
            } else {
                (b - sum) + a
            };
            total = Value::Float(sum);
        } else {
            total = vm.binary(BinaryOp::Add, &compensated(total, lost), &item)?;
            lost = 0.0;
        }
    }
    Ok(compensated(total, lost))
}

/// Adds a collected rounding error to a float total.
fn compensated(total: Value, lost: f64) -> Value {
    match total {
        Value::Float(total) if lost != 0.0 && lost.is_finite() => Value::Float(total + lost),
        total => total,
    }
}

fn extreme(vm: &mut Vm, args: &[Value], name: &str, op: BinaryOp) -> Result {
    let (options, rest) = args.split_at(2);
    let items = match rest {
        [] => return Err(type_error(format!("{name}() takes at least 1 argument"))),
        [iterable] => vm.collect(iterable)?,
        items => items.to_vec(),
    };
    let key = option(options, 0).cloned();
    let mut best: Option<(Value, Value)> = None;
    for item in items {
        let rank = match &key {
            Some(key) => vm.call(key, vec![item.clone()])?,
            None => item.clone(),
        };
        let better = match &best {
            Some((_, current)) => vm.compare(op, &rank, current)?,
            None => true,
        };
        if better {
            best = Some((item, rank));
        }
    }
    best.map(|(item, _)| item)
        .or_else(|| given(options, 1).cloned())
        .ok_or_else(|| value_error(format!("{name}() got an empty sequence")))
}

fn print(vm: &mut Vm, args: &[Value]) -> Result {
    let (options, items) = args.split_at(4);
    let piece = |index: usize, default: &str| -> Result<String> {
        option(options, index).map_or_else(
            || Ok(default.to_string()),
            |value| text(value, "print()").map(|text| text.to_string()),
        )
    };
    let separator = piece(0, " ")?;
    let end = piece(1, "\n")?;
    let flush = option(options, 2).is_some_and(Value::is_truthy);
    if let Some(file) = option(options, 3) {
        crate::stream::print_to(vm, file, items, (&separator, &end), flush)?;
        return Ok(Value::None);
    }
    let line = print_line(vm, items, &separator, &end)?;
    vm.output.write(&line);
    if flush {
        vm.output.flush();
    }
    Ok(Value::None)
}

/// Joins the items of `print` and its end.
pub fn print_line(vm: &mut Vm, items: &[Value], separator: &str, end: &str) -> Result<String> {
    let mut line = String::new();
    for (index, item) in items.iter().enumerate() {
        if index > 0 {
            line.push_str(separator);
        }
        match item {
            Value::Str(text) => line.push_str(text),
            item => line.push_str(&vm.str(item)?),
        }
    }
    line.push_str(end);
    Ok(line)
}

fn range(_: &mut Vm, args: &[Value]) -> Result {
    let number = |index: usize| integer(&args[index], "range()");
    let (start, stop, step) = match args.len() {
        1 => (0, number(0)?, 1),
        2 => (number(0)?, number(1)?, 1),
        3 => (number(0)?, number(1)?, number(2)?),
        _ => return Err(type_error("range() takes 1 to 3 arguments")),
    };
    if step == 0 {
        return Err(value_error("range() step cannot be zero"));
    }
    Ok(Value::Range(Rc::new(Range { start, stop, step })))
}

/// Reads an integer as `int(text, base)` does: spaces around it, a sign, a prefix such as `0x`,
/// single underscores between digits, and decimal digits of any script.
fn parse_int(text: &str, base: u32) -> Option<BigInt> {
    let text = text.trim_matches(methods::is_space);
    let (negative, body) = match text.strip_prefix('-') {
        Some(body) => (true, body),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    let prefix = body.get(..2).and_then(|prefix| match prefix {
        "0x" | "0X" => Some(16),
        "0o" | "0O" => Some(8),
        "0b" | "0B" => Some(2),
        _ => None,
    });
    let (radix, body) = match prefix {
        Some(radix) if base == 0 || base == radix => {
            let digits = &body[2..];
            (radix, digits.strip_prefix('_').unwrap_or(digits))
        }
        _ => (if base == 0 { 10 } else { base }, body),
    };
    let mut digits = Vec::with_capacity(body.len());
    // An underscore must stand between two digits.
    let mut after_digit = false;
    for char in body.chars() {
        if char == '_' && after_digit {
            after_digit = false;
            continue;
        }
        let digit = char
            .to_digit(36)
            .or_else(|| methods::decimal_value(char))
            .filter(|digit| *digit < radix)?;
        digits.push(u8::try_from(digit).ok()?);
        after_digit = true;
    }
    // Like a literal of the language, a text without a base has no zeros in front.
    let zeros = base == 0 && prefix.is_none() && digits.len() > 1 && digits[0] == 0;
    // The bound keeps conversion time reasonable for untrusted input.
    if !after_digit || digits.len() > 10_000 || zeros && digits.iter().any(|digit| *digit != 0) {
        return None;
    }
    let sign = if negative { Sign::Minus } else { Sign::Plus };
    BigInt::from_radix_be(sign, &digits, radix)
}

fn int(_: &mut Vm, args: &[Value]) -> Result {
    let Some(value) = args.first() else {
        return Ok(Value::Int(0));
    };
    if let Value::Str(text) = value {
        let base = given(args, 1).map_or(Ok(10), |base| integer(base, "int()"))?;
        let base = u32::try_from(base)
            .ok()
            .filter(|base| matches!(base, 0 | 2..=36))
            .ok_or_else(|| value_error("int() base must be >= 2 and <= 36, or 0"))?;
        return parse_int(text, base).map(Value::big).ok_or_else(|| {
            value_error(format!(
                "invalid literal for int() with base {base}: {}",
                crate::format::str_repr(&text.chars().take(200).collect::<String>())
            ))
        });
    }
    match value.number() {
        Some(Number::Int(number)) => Ok(Value::Int(number)),
        Some(Number::Big(_)) => Ok(value.clone()),
        Some(Number::Float(number)) => float_to_int(number),
        None => Err(type_error(format!(
            "cannot convert `{}` to int",
            value.type_name()
        ))),
    }
}

fn float(_: &mut Vm, args: &[Value]) -> Result {
    let Some(value) = args.first() else {
        return Ok(Value::Float(0.0));
    };
    if let Value::Str(text) = value {
        return text
            .trim()
            .replace('_', "")
            .parse()
            .map(Value::Float)
            .map_err(|_| {
                value_error(format!(
                    "could not convert string to float: {}",
                    crate::format::str_repr(text)
                ))
            });
    }
    match value.number() {
        Some(number) => number.to_f64().map(Value::Float),
        None => Err(type_error(format!(
            "cannot convert `{}` to float",
            value.type_name()
        ))),
    }
}

fn dict(vm: &mut Vm, args: &[Value]) -> Result {
    let mut out = Dict::default();
    match args.first() {
        None => {}
        Some(Value::Dict(items)) => out = items.borrow().clone(),
        Some(items) => {
            for pair in vm.collect(items)? {
                let mut pair = vm.unpack(&pair, 2)?.into_iter();
                if let (Some(key), Some(value)) = (pair.next(), pair.next()) {
                    out.insert(key, value)?;
                }
            }
        }
    }
    Ok(Value::dict(out))
}

impl Vm {
    fn absolute(&mut self, value: &Value) -> Result {
        if let Value::Moment(moment) = value
            && let Some(result) = datetime::absolute(moment)
        {
            return Ok(result);
        }
        match value.number() {
            Some(Number::Float(number)) => Ok(Value::Float(number.abs())),
            Some(number) if number.compare(&Number::Int(0)) == Some(Ordering::Less) => {
                self.unary(rsl_bytecode::UnaryOp::Minus, value)
            }
            Some(_) => self.unary(rsl_bytecode::UnaryOp::Plus, value),
            None if crate::ops::class_method(value, "__abs__").is_some() => {
                self.call_method(value, "__abs__", Vec::new())
            }
            None => Err(type_error(format!(
                "abs() expects a number, found `{}`",
                value.type_name()
            ))),
        }
    }

    /// Returns whether some item has the given truth.
    fn any_match(&mut self, iterable: &Value, wanted: bool) -> Result<bool> {
        let iterator = self.iterator(iterable)?;
        while let Some(item) = self.next(&iterator)? {
            if self.truthy(&item)? == wanted {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Sorts items, keeping the order of equal ones.
    pub fn sort(
        &mut self,
        items: Vec<Value>,
        key: Option<&Value>,
        reverse: Option<&Value>,
    ) -> Result<Vec<Value>> {
        let reverse = match reverse {
            Some(value) if !matches!(value, Value::Undef) => self.truthy(value)?,
            _ => false,
        };
        let key = key.filter(|key| !matches!(key, Value::None | Value::Undef));
        let mut ranked = Vec::with_capacity(items.len());
        for item in items {
            let rank = match key {
                Some(key) => Some(self.call(key, vec![item.clone()])?),
                None => None,
            };
            ranked.push((rank, item));
        }
        // Comparisons can fail, so remember the first error and finish with any order.
        let mut failed = None;
        ranked.sort_by(|(left_rank, left), (right_rank, right)| {
            let a = left_rank.as_ref().unwrap_or(left);
            let b = right_rank.as_ref().unwrap_or(right);
            let (a, b) = if reverse { (b, a) } else { (a, b) };
            match (a, b) {
                (Value::Int(a), Value::Int(b)) => return a.cmp(b),
                (Value::Str(a), Value::Str(b)) => return (***a).cmp(&***b),
                _ => {}
            }
            if failed.is_some() {
                return Ordering::Equal;
            }
            let mut less = |a: &Value, b: &Value| match self.compare(BinaryOp::Lt, a, b) {
                Ok(less) => less,
                Err(raised) => {
                    failed = Some(raised);
                    false
                }
            };
            if less(a, b) {
                Ordering::Less
            } else if less(b, a) {
                Ordering::Greater
            } else {
                Ordering::Equal
            }
        });
        failed.map_or_else(
            || Ok(ranked.into_iter().map(|(_, item)| item).collect()),
            Err,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn type_checker_and_runtime_agree_on_builtins() {
        let mut names = SymMap::default();
        install(&mut names);
        for name in rsl_types::BUILTINS {
            assert!(names.contains_key(&Sym::new(name)), "{name} is missing");
        }
        assert_eq!(names.len(), rsl_types::BUILTINS.len());
    }
}
