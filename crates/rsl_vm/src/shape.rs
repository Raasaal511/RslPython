//! Turns decoded JSON and database rows into values of the types that a program asks for.

use std::fmt::Write as _;
use std::rc::Rc;

use num_bigint::BigInt;
use rsl_bytecode::{Moment as Kind, Type};

use crate::datetime::{self, Moment};
use crate::dict::Dict;

use crate::error::{Raise, Result, type_error, value_error};
use crate::interp::Vm;
use crate::value::{BuiltinType, Class, Function, Generic, Sym, Value};

/// Type whose classes are found already.
#[derive(Clone, Debug)]
pub enum Shape {
    Any,
    Int,
    Float,
    Str,
    Bytes,
    Bool,
    None,
    Moment(Kind),
    List(Box<Self>),
    Set(Box<Self>),
    Dict(Box<(Self, Self)>),
    /// `tuple[A, B]`.
    Tuple(Vec<Self>),
    /// `tuple[T, ...]`.
    TupleAll(Box<Self>),
    Class(Rc<Class>),
    Union(Vec<Self>),
}

/// Field that the constructor of a data class takes.
#[derive(Debug)]
struct Field {
    name: String,
    shape: Shape,
    required: bool,
}

/// How to build a data class.
#[derive(Debug)]
pub struct Plan {
    fields: Vec<Field>,
}

/// Why a value could not be converted.
enum Fail {
    /// The data does not fit. Steps lead to the wrong part, the innermost first.
    Data(Vec<String>, String),
    /// The program raised an exception.
    Raised(Box<Raise>),
}

impl From<Box<Raise>> for Fail {
    fn from(raised: Box<Raise>) -> Self {
        Self::Raised(raised)
    }
}

impl Fail {
    /// Adds the place that contains the wrong part.
    fn inside(mut self, step: impl FnOnce() -> String) -> Self {
        if let Self::Data(steps, _) = &mut self {
            steps.push(step());
        }
        self
    }
}

type Converted<T = Value> = std::result::Result<T, Fail>;

/// Converts freshly decoded data to a type such as `User` or `list[User]`.
///
/// Lists are changed in place, so nothing else may hold `value`.
pub fn convert(vm: &mut Vm, value: Value, kind: &Value) -> Result {
    apply(vm, value, &of_value(kind)?)
}

/// Converts every item of a fresh list to a type.
pub fn convert_items(vm: &mut Vm, items: Value, kind: &Value) -> Result {
    apply(vm, items, &Shape::List(Box::new(of_value(kind)?)))
}

/// Fails unless `kind` is a type that data can be converted to.
pub fn check(kind: &Value) -> Result<()> {
    match of_value(kind)? {
        Shape::Class(class) if class.data().is_none() => Err(not_data(&class)),
        _ => Ok(()),
    }
}

fn apply(vm: &mut Vm, value: Value, shape: &Shape) -> Result {
    fit(vm, value, shape).map_err(|fail| match fail {
        Fail::Raised(raised) => raised,
        Fail::Data(steps, message) => {
            let path: String = steps.into_iter().rev().collect();
            let path = path.strip_prefix('.').unwrap_or(&path);
            value_error(if path.is_empty() {
                message
            } else {
                format!("{path}: {message}")
            })
        }
    })
}

/// Reads a type that a program passed as a value.
pub fn of_value(kind: &Value) -> Result<Shape> {
    let any = || Box::new(Shape::Any);
    Ok(match kind {
        Value::None => Shape::None,
        Value::Class(class) => Shape::Class(Rc::clone(class)),
        Value::Type(BuiltinType::Object) => Shape::Any,
        Value::Type(BuiltinType::Int) => Shape::Int,
        Value::Type(BuiltinType::Float) => Shape::Float,
        Value::Type(BuiltinType::Str) => Shape::Str,
        Value::Type(BuiltinType::Bytes) => Shape::Bytes,
        Value::Type(kind) if let Some(kind) = kind.moment() => Shape::Moment(kind),
        Value::Type(BuiltinType::Bool) => Shape::Bool,
        Value::Type(BuiltinType::List) => Shape::List(any()),
        Value::Type(BuiltinType::Set) => Shape::Set(any()),
        Value::Type(BuiltinType::Dict) => Shape::Dict(Box::new((Shape::Any, Shape::Any))),
        Value::Type(BuiltinType::Tuple) => Shape::TupleAll(any()),
        Value::Generic(generic) => {
            let mut args = generic
                .args
                .iter()
                .map(of_value)
                .collect::<Result<Vec<_>>>()?;
            match (generic.base, args.len()) {
                (None, _) => Shape::Union(args),
                (Some(BuiltinType::Tuple), _) => Shape::Tuple(args),
                (Some(BuiltinType::Dict), 2) => {
                    let value = args.remove(1);
                    Shape::Dict(Box::new((args.remove(0), value)))
                }
                (Some(BuiltinType::Set), _) => Shape::Set(Box::new(args.remove(0))),
                _ => Shape::List(Box::new(args.remove(0))),
            }
        }
        other => {
            return Err(type_error(format!(
                "expected a type such as `User` or `list[User]`, found `{}`",
                other.type_name()
            )));
        }
    })
}

/// Finds the classes that type names mean in one place of a program.
trait Names {
    fn find(&self, vm: &Vm, name: &str) -> Option<Rc<Class>>;

    /// Class or function that declares the types.
    fn owner(&self) -> &str;
}

impl Names for Rc<Class> {
    fn find(&self, vm: &Vm, name: &str) -> Option<Self> {
        vm.class_for(self, name)
    }

    fn owner(&self) -> &str {
        &self.name
    }
}

impl Names for Function {
    fn find(&self, vm: &Vm, name: &str) -> Option<Rc<Class>> {
        vm.class_in(self.code.linked.namespace, name)
    }

    fn owner(&self) -> &str {
        self.code.name()
    }
}

/// Reads a type that a function declares.
pub fn of_function(vm: &Vm, ty: &Type, function: &Function) -> Result<Shape> {
    of_type(vm, ty, function)
}

/// Reads a declared type.
fn of_type(vm: &Vm, ty: &Type, owner: &impl Names) -> Result<Shape> {
    let nested = |ty: &Type| of_type(vm, ty, owner).map(Box::new);
    let all = |types: &[Type]| {
        types
            .iter()
            .map(|ty| of_type(vm, ty, owner))
            .collect::<Result<Vec<_>>>()
    };
    let any = || Box::new(Shape::Any);
    Ok(match ty {
        Type::Any => Shape::Any,
        Type::Int => Shape::Int,
        Type::Float => Shape::Float,
        Type::Str => Shape::Str,
        Type::Bytes => Shape::Bytes,
        Type::Moment(kind) => Shape::Moment(*kind),
        Type::Bool => Shape::Bool,
        Type::None => Shape::None,
        Type::List => Shape::List(any()),
        Type::Tuple => Shape::TupleAll(any()),
        Type::Dict => Shape::Dict(Box::new((Shape::Any, Shape::Any))),
        Type::Set => Shape::Set(any()),
        Type::ListOf(item) => Shape::List(nested(item)?),
        Type::SetOf(item) => Shape::Set(nested(item)?),
        Type::DictOf(pair) => Shape::Dict(Box::new((
            of_type(vm, &pair.0, owner)?,
            of_type(vm, &pair.1, owner)?,
        ))),
        Type::TupleOf(types) => Shape::Tuple(all(types)?),
        Type::TupleAll(item) => Shape::TupleAll(nested(item)?),
        Type::Union(types) => Shape::Union(all(types)?),
        Type::Class(name) => {
            let class = owner.find(vm, name).map(Shape::Class);
            // The type came through another module of the program.
            let mut moments = Kind::ALL.into_iter().filter(|kind| kind.name() == name);
            let shape = class.or_else(|| moments.next().map(Shape::Moment));
            shape.ok_or_else(|| {
                type_error(format!(
                    "`{}` refers to `{name}`, which is not a class at the top level of its module",
                    owner.owner()
                ))
            })?
        }
    })
}

pub fn not_data(class: &Class) -> Box<Raise> {
    type_error(format!(
        "`{}` must be a data class to be built from data",
        class.name
    ))
}

/// Reads the declared type of a field.
pub fn of_field(vm: &Vm, class: &Rc<Class>, name: &str) -> Result<Shape> {
    match class.declared(Sym::new(name)) {
        Some((None, ty)) => of_type(vm, &ty, class),
        Some((Some(owner), ty)) => of_type(vm, &ty, &owner),
        None => Ok(Shape::Any),
    }
}

fn plan(vm: &mut Vm, class: &Rc<Class>) -> Result<Rc<Plan>> {
    if let Some(plan) = vm.plans.get(&class.id) {
        return Ok(Rc::clone(plan));
    }
    let Some(data) = class.data() else {
        return Err(not_data(class));
    };
    let mut fields = Vec::new();
    for field in data.iter().filter(|field| field.init) {
        let shape = of_field(vm, class, &field.name)?;
        fields.push(Field {
            name: field.name.clone(),
            shape,
            required: field.required,
        });
    }
    let plan = Rc::new(Plan { fields });
    vm.plans.insert(class.id, Rc::clone(&plan));
    Ok(plan)
}

fn fit(vm: &mut Vm, value: Value, shape: &Shape) -> Converted {
    match (shape, &value) {
        (Shape::Any, _)
        | (Shape::Int, Value::Int(_) | Value::Big(_))
        | (Shape::Float, Value::Float(_))
        | (Shape::Str, Value::Str(_))
        | (Shape::Bytes, Value::Bytes(_))
        | (Shape::Bool, Value::Bool(_))
        | (Shape::None, Value::None) => Ok(value),
        // JSON has one kind of number, so `10` is a price too.
        (Shape::Float, Value::Int(_) | Value::Big(_)) => {
            let number = value.number().map(|number| number.to_f64());
            Ok(number.transpose()?.map_or(value, Value::Float))
        }
        (Shape::Moment(kind), Value::Moment(moment)) if moment.kind() == *kind => Ok(value),
        (Shape::Moment(kind), Value::Str(text)) if example(*kind).is_some() => moment(*kind, text),
        (Shape::List(item), Value::List(items)) => {
            if !matches!(**item, Shape::Any) {
                fit_items(vm, &mut items.borrow_mut(), |_| item)?;
            }
            Ok(value)
        }
        (Shape::TupleAll(item), Value::List(items)) => {
            let mut items = items.take();
            fit_items(vm, &mut items, |_| item)?;
            Ok(Value::tuple(items))
        }
        (Shape::Tuple(shapes), Value::List(items)) => {
            let mut items = items.take();
            if items.len() != shapes.len() {
                let (expected, found) = (shapes.len(), items.len());
                let message = format!("expected {expected} elements, found {found}");
                return Err(Fail::Data(Vec::new(), message));
            }
            fit_items(vm, &mut items, |index| &shapes[index])?;
            Ok(Value::tuple(items))
        }
        (Shape::Set(item), Value::List(items)) => {
            let mut items = items.take();
            fit_items(vm, &mut items, |_| item)?;
            let mut set = Dict::default();
            for item in items {
                set.insert(item, Value::None)?;
            }
            Ok(Value::set(set))
        }
        (Shape::Dict(pair), Value::Dict(items)) => {
            if matches!(**pair, (Shape::Any | Shape::Str, Shape::Any)) {
                return Ok(value);
            }
            let mut out = Dict::default();
            for (key, value) in items.take().iter() {
                let step = || match key {
                    Value::Str(text) => format!("[{:?}]", &***text),
                    _ => String::new(),
                };
                let fitted = fit_key(key, &pair.0).map_err(|fail| fail.inside(step))?;
                let value = fit(vm, value.clone(), &pair.1).map_err(|fail| fail.inside(step))?;
                out.insert(fitted, value)?;
            }
            Ok(Value::dict(out))
        }
        (Shape::Class(class), Value::Dict(items)) => build(vm, class, &items.borrow()),
        (Shape::Union(members), _) => fit_union(vm, &value, members, shape),
        _ => Err(mismatch(shape, &value)),
    }
}

fn fit_items<'a>(
    vm: &mut Vm,
    items: &mut [Value],
    shape: impl Fn(usize) -> &'a Shape,
) -> Converted<()> {
    for (index, item) in items.iter_mut().enumerate() {
        *item = fit(vm, std::mem::take(item), shape(index))
            .map_err(|fail| fail.inside(|| format!("[{index}]")))?;
    }
    Ok(())
}

/// Text that a type reads, as an example for error messages.
const fn example(kind: Kind) -> Option<&'static str> {
    match kind {
        Kind::DateTime => Some("a date and time such as `2024-05-01T12:30:00Z`"),
        Kind::Date => Some("a date such as `2024-05-01`"),
        Kind::Time => Some("a time such as `12:30:00`"),
        _ => None,
    }
}

/// Reads a date or a time from ISO 8601 text.
fn moment(kind: Kind, text: &str) -> Converted {
    let found = Moment::from_iso(kind, text).map(datetime::value);
    found.ok_or_else(|| {
        let expected = example(kind).unwrap_or_default();
        let found: String = text.chars().take(50).collect();
        let found = crate::format::str_repr(&found);
        Fail::Data(Vec::new(), format!("expected {expected}, found {found}"))
    })
}

/// JSON writes every key as a string, so `dict[int, T]` reads numbers from them.
fn fit_key(key: &Value, shape: &Shape) -> Converted {
    match (shape, key) {
        (Shape::Any | Shape::Str, _) => Ok(key.clone()),
        (Shape::Int, Value::Str(text)) => match text.parse() {
            Ok(number) => Ok(Value::Int(number)),
            Err(_) => Err(Fail::Data(Vec::new(), "the key is not an `int`".into())),
        },
        (Shape::Moment(kind), Value::Str(text)) if example(*kind).is_some() => moment(*kind, text),
        _ => Err(type_error(format!(
            "JSON object keys cannot be read as `{}`",
            describe(shape)
        ))
        .into()),
    }
}

fn build(vm: &mut Vm, class: &Rc<Class>, items: &Dict) -> Converted {
    let plan = plan(vm, class)?;
    let mut keywords = Vec::with_capacity(plan.fields.len());
    for field in &plan.fields {
        let step = || format!(".{}", field.name);
        match items.get_str(&field.name) {
            Some(value) => {
                let value =
                    fit(vm, value.clone(), &field.shape).map_err(|fail| fail.inside(step))?;
                keywords.push((field.name.clone(), value));
            }
            None if field.required => {
                return Err(Fail::Data(vec![step()], "the field is missing".into()));
            }
            None => {}
        }
    }
    Ok(vm.call_with(&Value::Class(Rc::clone(class)), Vec::new(), keywords)?)
}

fn fit_union(vm: &mut Vm, value: &Value, members: &[Shape], shape: &Shape) -> Converted {
    // `float` takes integers, but only when no member is made for them.
    let exact: Vec<&Shape> = members.iter().filter(|it| accepts(it, value)).collect();
    let candidates = if exact.is_empty() {
        members.iter().collect()
    } else {
        exact
    };
    if let [only] = candidates[..] {
        return fit(vm, value.clone(), only);
    }
    for member in candidates {
        // A failed attempt must not change the value that the next one gets.
        match fit(vm, copy(value), member) {
            Err(Fail::Data(..)) => {}
            done => return done,
        }
    }
    Err(mismatch(shape, value))
}

/// Returns whether the kind of a JSON value suits a type. The contents may still be wrong.
const fn accepts(shape: &Shape, value: &Value) -> bool {
    matches!(
        (shape, value),
        (Shape::Any, _)
            | (Shape::Int, Value::Int(_) | Value::Big(_))
            | (Shape::Float, Value::Float(_))
            | (
                Shape::Str | Shape::Moment(Kind::DateTime | Kind::Date | Kind::Time),
                Value::Str(_)
            )
            | (Shape::Bytes, Value::Bytes(_))
            | (Shape::Moment(_), Value::Moment(_))
            | (Shape::Bool, Value::Bool(_))
            | (Shape::None, Value::None)
            | (
                Shape::List(_) | Shape::Set(_) | Shape::Tuple(_) | Shape::TupleAll(_),
                Value::List(_)
            )
            | (Shape::Dict(_) | Shape::Class(_), Value::Dict(_))
    )
}

/// Copies the containers of decoded JSON.
fn copy(value: &Value) -> Value {
    match value {
        Value::List(items) => Value::list(items.borrow().iter().map(copy).collect()),
        Value::Dict(items) => {
            let mut out = Dict::default();
            for (key, value) in items.borrow().iter() {
                // Keys of JSON objects are strings, which are always hashable.
                let _ = out.insert(key.clone(), copy(value));
            }
            Value::dict(out)
        }
        value => value.clone(),
    }
}

fn mismatch(shape: &Shape, value: &Value) -> Fail {
    let (expected, found) = (describe(shape), value.type_name());
    Fail::Data(
        Vec::new(),
        format!("expected `{expected}`, found `{found}`"),
    )
}

pub fn describe(shape: &Shape) -> String {
    let list = |shapes: &[Shape], separator: &str| {
        let names: Vec<String> = shapes.iter().map(describe).collect();
        names.join(separator)
    };
    match shape {
        Shape::Any => "Any".into(),
        Shape::Int => "int".into(),
        Shape::Float => "float".into(),
        Shape::Str => "str".into(),
        Shape::Bytes => "bytes".into(),
        Shape::Moment(kind) => kind.name().into(),
        Shape::Bool => "bool".into(),
        Shape::None => "None".into(),
        Shape::List(item) if matches!(**item, Shape::Any) => "list".into(),
        Shape::List(item) => format!("list[{}]", describe(item)),
        Shape::Set(item) if matches!(**item, Shape::Any) => "set".into(),
        Shape::Set(item) => format!("set[{}]", describe(item)),
        Shape::Dict(pair) if matches!(**pair, (Shape::Any, Shape::Any)) => "dict".into(),
        Shape::Dict(pair) => format!("dict[{}, {}]", describe(&pair.0), describe(&pair.1)),
        Shape::Tuple(shapes) => format!("tuple[{}]", list(shapes, ", ")),
        Shape::TupleAll(item) if matches!(**item, Shape::Any) => "tuple".into(),
        Shape::TupleAll(item) => format!("tuple[{}, ...]", describe(item)),
        Shape::Class(class) => class.name.clone(),
        Shape::Union(shapes) => list(shapes, " | "),
    }
}

/// Reads a value from text, such as a part of a URL. Returns `None` when it does not fit.
pub fn parse(text: &str, shape: &Shape) -> Option<Value> {
    match shape {
        Shape::Any | Shape::Str => Some(Value::str(text)),
        Shape::Int => text.parse::<BigInt>().ok().map(Value::big),
        Shape::Float => {
            let number = text.parse().ok().filter(|number: &f64| number.is_finite());
            number.map(Value::Float)
        }
        Shape::Bool => match text {
            "true" | "True" | "1" => Some(Value::Bool(true)),
            "false" | "False" | "0" => Some(Value::Bool(false)),
            _ => None,
        },
        Shape::Moment(kind) if example(*kind).is_some() => {
            Moment::from_iso(*kind, text).map(datetime::value)
        }
        Shape::Union(members) => members.iter().find_map(|member| parse(text, member)),
        _ => None,
    }
}

/// Returns whether `parse` can read a type.
pub fn is_text(shape: &Shape) -> bool {
    match shape {
        Shape::Any | Shape::Str | Shape::Int | Shape::Float | Shape::Bool => true,
        Shape::Moment(kind) => example(*kind).is_some(),
        // `int | None` is an optional number.
        Shape::Union(members) => members
            .iter()
            .all(|member| matches!(member, Shape::None) || is_text(member)),
        _ => false,
    }
}

/// Returns a type as a program can hold it.
pub fn to_value(shape: &Shape) -> Result {
    let all = |shapes: &[Shape]| shapes.iter().map(to_value).collect::<Result<Vec<_>>>();
    let of = |base: BuiltinType, shapes: &[&Shape]| {
        if shapes.iter().all(|shape| matches!(shape, Shape::Any)) {
            return Ok(Value::Type(base));
        }
        let args = shapes.iter().map(|shape| to_value(shape));
        Ok(generic(Some(base), args.collect::<Result<Vec<_>>>()?))
    };
    match shape {
        Shape::Any => Ok(Value::Type(BuiltinType::Object)),
        Shape::Int => Ok(Value::Type(BuiltinType::Int)),
        Shape::Float => Ok(Value::Type(BuiltinType::Float)),
        Shape::Str => Ok(Value::Type(BuiltinType::Str)),
        Shape::Bytes => Ok(Value::Type(BuiltinType::Bytes)),
        Shape::Bool => Ok(Value::Type(BuiltinType::Bool)),
        Shape::None => Ok(Value::None),
        Shape::Moment(kind) => Ok(Value::Type(match kind {
            Kind::DateTime => BuiltinType::DateTime,
            Kind::Date => BuiltinType::Date,
            Kind::Time => BuiltinType::Time,
            Kind::Delta => BuiltinType::TimeDelta,
            Kind::Zone => BuiltinType::TimeZone,
            Kind::ZoneInfo => BuiltinType::ZoneInfo,
        })),
        Shape::List(item) => of(BuiltinType::List, &[item]),
        Shape::Set(item) => of(BuiltinType::Set, &[item]),
        Shape::Dict(pair) => of(BuiltinType::Dict, &[&pair.0, &pair.1]),
        Shape::Tuple(items) => Ok(generic(Some(BuiltinType::Tuple), all(items)?)),
        Shape::TupleAll(item) if matches!(**item, Shape::Any) => {
            Ok(Value::Type(BuiltinType::Tuple))
        }
        Shape::TupleAll(_) => {
            let name = describe(shape);
            Err(type_error(format!(
                "`{name}` is not supported here, use a list"
            )))
        }
        Shape::Class(class) => Ok(Value::Class(Rc::clone(class))),
        Shape::Union(members) => Ok(generic(None, all(members)?)),
    }
}

/// Creates `list[int]` and similar types as values.
pub fn subscript(base: BuiltinType, index: &Value) -> Result {
    let args = match index {
        Value::Tuple(items) => items.to_vec(),
        item => vec![item.clone()],
    };
    let fits = match base {
        BuiltinType::List | BuiltinType::Set => args.len() == 1,
        BuiltinType::Dict => args.len() == 2,
        BuiltinType::Tuple => !args.is_empty(),
        _ => {
            return Err(type_error(format!(
                "`{}` does not take types in brackets",
                base.name()
            )));
        }
    };
    if !fits {
        let name = base.name();
        return Err(type_error(format!(
            "wrong number of types in `{name}[...]`"
        )));
    }
    if let Some(wrong) = args.iter().find(|arg| !is_type(arg)) {
        return Err(type_error(format!(
            "expected a type in `{}[...]`, found `{}`",
            base.name(),
            wrong.type_name()
        )));
    }
    Ok(generic(Some(base), args))
}

/// Creates `A | B`, or returns `None` when the operands are not types.
pub fn union(left: &Value, right: &Value) -> Option<Value> {
    let both_none = matches!((left, right), (Value::None, Value::None));
    if both_none || !is_type(left) || !is_type(right) {
        return None;
    }
    let mut args = Vec::new();
    for side in [left, right] {
        match side {
            Value::Generic(generic) if generic.base.is_none() => {
                args.extend(generic.args.iter().cloned());
            }
            side => args.push(side.clone()),
        }
    }
    Some(generic(None, args))
}

fn generic(base: Option<BuiltinType>, args: Vec<Value>) -> Value {
    Value::Generic(Rc::new(Generic { base, args }))
}

const fn is_type(value: &Value) -> bool {
    matches!(
        value,
        Value::None | Value::Type(_) | Value::Class(_) | Value::Generic(_)
    )
}

/// Writes a type as a program spells it.
pub fn write_type(out: &mut String, value: &Value) {
    let (base, args) = match value {
        Value::Generic(generic) => (generic.base, &generic.args),
        Value::Class(class) => return out.push_str(&class.name),
        Value::Type(kind) => return out.push_str(kind.name()),
        _ => return out.push_str("None"),
    };
    if let Some(base) = base {
        let _ = write!(out, "{}[", base.name());
    }
    for (index, arg) in args.iter().enumerate() {
        if index > 0 {
            out.push_str(if base.is_some() { ", " } else { " | " });
        }
        write_type(out, arg);
    }
    if base.is_some() {
        out.push(']');
    }
}
