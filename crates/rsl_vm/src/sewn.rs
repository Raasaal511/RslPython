//! What `sewn` needs to know about types: signatures of handlers and JSON Schema.

use std::collections::HashMap;
use std::rc::Rc;

use rsl_bytecode::{Moment as Kind, ParamKind};

use crate::builtins::{natives, text as text_of};
use crate::dict::Dict;
use crate::error::{Result, type_error, value_error};
use crate::interp::Vm;
use crate::shape::{self, Shape};
use crate::value::{Class, Native, Value};

pub static FUNCTIONS: &[Native] = natives! {
    "convert"("value", "type") 2 |vm, args| shape::convert(vm, args[0].clone(), &args[1]);
    "parse"("text", "type") 2 |_, args| {
        let shape = shape::of_value(&args[1])?;
        let text = text_of(&args[0], "parse()")?;
        shape::parse(&text, &shape).ok_or_else(|| {
            let found: String = text.chars().take(50).collect();
            let (expected, found) = (shape::describe(&shape), crate::format::str_repr(&found));
            value_error(format!("expected `{expected}`, found {found}"))
        })
    };
    "is_text"("type") 1 |_, args| Ok(Value::Bool(shape::is_text(&shape::of_value(&args[0])?)));
    "signature"("handler") 1 |vm, args| signature(vm, &args[0]);
    "schemas"("types") 1 |vm, args| {
        let Value::List(types) = &args[0] else {
            return Err(type_error("schemas() expects a list"));
        };
        let types = types.borrow().clone();
        let mut schemas = Schemas::default();
        let mut found = Vec::with_capacity(types.len());
        for kind in &types {
            let shape = shape::of_value(kind)?;
            found.push(schemas.describe(vm, &shape)?);
        }
        Ok(Value::tuple(vec![Value::list(found), Value::dict(schemas.classes)]))
    };
};

/// Returns parameters as `(name, type, default)`, the type of the result, and whether the
/// function declares it. A default is a list, which is empty when there is none.
fn signature(vm: &Vm, handler: &Value) -> Result {
    let (function, skip) = match handler {
        Value::Function(function) => (function, 0),
        Value::Method(method) if let Value::Function(function) = &method.function => (function, 1),
        other => {
            let found = other.type_name();
            return Err(type_error(format!(
                "a handler must be a function, found `{found}`"
            )));
        }
    };
    let chunk = &function.code.linked.chunk;
    let defaults = function.defaults.borrow();
    let mut params = Vec::new();
    for param in chunk.params.iter().skip(skip) {
        if matches!(param.kind, ParamKind::Star | ParamKind::DoubleStar) {
            let (handler, name) = (&chunk.name, &param.name);
            return Err(type_error(format!(
                "handler `{handler}` takes any arguments with `{name}`, declare them one by one"
            )));
        }
        let shape = shape::of_function(vm, &param.ty, function)?;
        let default = param
            .default
            .and_then(|index| defaults.get(usize::from(index)));
        params.push(Value::tuple(vec![
            Value::str(param.name.as_str()),
            shape::to_value(&shape)?,
            Value::list(default.cloned().into_iter().collect()),
        ]));
    }
    let returns = match &chunk.returns {
        Some(ty) => shape::to_value(&shape::of_function(vm, ty, function)?)?,
        None => Value::None,
    };
    let declared = Value::Bool(chunk.returns.is_some());
    Ok(Value::tuple(vec![Value::list(params), returns, declared]))
}

/// Schemas of classes, which other schemas refer to by name.
#[derive(Default)]
struct Schemas {
    classes: Dict,
    /// Names by the number of the class. Classes of different modules may share a name.
    names: HashMap<u32, String>,
}

impl Schemas {
    fn describe(&mut self, vm: &Vm, shape: &Shape) -> Result {
        Ok(match shape {
            Shape::Any => Value::dict(Dict::default()),
            Shape::Int => simple("integer"),
            Shape::Float => simple("number"),
            Shape::Str => simple("string"),
            Shape::Bool => simple("boolean"),
            Shape::None => simple("null"),
            Shape::Moment(Kind::DateTime) => text("date-time"),
            Shape::Moment(Kind::Date) => text("date"),
            Shape::Moment(Kind::Time) => text("time"),
            Shape::Moment(kind) => return Err(not_json(kind.name())),
            Shape::Bytes => return Err(not_json("bytes")),
            Shape::List(item) | Shape::Set(item) | Shape::TupleAll(item) => {
                let item = self.describe(vm, item)?;
                object([("type", Value::str("array")), ("items", item)])
            }
            Shape::Tuple(items) => {
                let count = i64::try_from(items.len()).unwrap_or(i64::MAX);
                object([
                    ("type", Value::str("array")),
                    ("prefixItems", self.describe_all(vm, items)?),
                    ("minItems", Value::Int(count)),
                    ("maxItems", Value::Int(count)),
                ])
            }
            Shape::Dict(pair) => {
                let value = self.describe(vm, &pair.1)?;
                object([
                    ("type", Value::str("object")),
                    ("additionalProperties", value),
                ])
            }
            Shape::Union(members) => object([("anyOf", self.describe_all(vm, members)?)]),
            Shape::Class(class) => {
                let name = self.class(vm, class)?;
                object([("$ref", Value::str(format!("#/components/schemas/{name}")))])
            }
        })
    }

    fn describe_all(&mut self, vm: &Vm, shapes: &[Shape]) -> Result {
        let schemas = shapes.iter().map(|shape| self.describe(vm, shape));
        Ok(Value::list(schemas.collect::<Result<Vec<_>>>()?))
    }

    /// Describes a data class once and returns the name of its schema.
    fn class(&mut self, vm: &Vm, class: &Rc<Class>) -> Result<String> {
        if let Some(name) = self.names.get(&class.id) {
            return Ok(name.clone());
        }
        let data = class.data().ok_or_else(|| shape::not_data(class))?;
        let mut name = class.name.clone();
        let mut number = 2;
        while self.names.values().any(|known| *known == name) {
            name = format!("{}{number}", class.name);
            number += 1;
        }
        // Known before its fields are read, because a class may contain itself.
        self.names.insert(class.id, name.clone());
        let mut properties = Dict::default();
        let mut required = Vec::new();
        for field in data.iter() {
            let shape = shape::of_field(vm, class, &field.name)?;
            properties.insert_str(&field.name, self.describe(vm, &shape)?);
            if field.init && field.required {
                required.push(Value::str(field.name.as_str()));
            }
        }
        let mut schema = Dict::default();
        schema.insert_str("type", Value::str("object"));
        schema.insert_str("properties", Value::dict(properties));
        if !required.is_empty() {
            schema.insert_str("required", Value::list(required));
        }
        self.classes.insert_str(&name, Value::dict(schema));
        Ok(name)
    }
}

fn object<const N: usize>(items: [(&str, Value); N]) -> Value {
    let mut out = Dict::default();
    for (key, value) in items {
        out.insert_str(key, value);
    }
    Value::dict(out)
}

fn simple(kind: &str) -> Value {
    object([("type", Value::str(kind))])
}

fn text(format: &str) -> Value {
    object([
        ("type", Value::str("string")),
        ("format", Value::str(format)),
    ])
}

fn not_json(name: &str) -> Box<crate::error::Raise> {
    type_error(format!("`{name}` cannot be sent as JSON"))
}
