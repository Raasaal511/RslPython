//! Operators, attributes, indexing, iteration, and text conversion.

use std::cell::RefCell;
use std::cmp::Ordering;
use std::rc::Rc;

use rsl_bytecode::{BinaryOp, UnaryOp};

use crate::bytes;
use crate::datetime;
use crate::dict::Dict;
use crate::error::{Raise, Raised, Result, raise, type_error, value_error};
use crate::format::{float_repr, str_repr};
use crate::http;
use crate::interp::{Vm, bind_method, matches_type, range_iter, wrong_field};
use crate::methods::{find_method, static_attribute};
use crate::number::{Number, arithmetic};
use crate::percent::{self, Missing};
use crate::shape;
use crate::value::{
    Class, DescriptorKind, Instance, Iter, ModuleKind, ModuleObject, Range, Str, Sym, Value,
};

/// Containers that may be printed inside each other.
const MAX_PRINT_DEPTH: usize = 200;
/// Containers that may be compared inside each other.
const MAX_COMPARE_DEPTH: usize = 1000;
/// Largest string or list produced by repetition.
const MAX_REPEAT: usize = 1 << 30;

impl Vm {
    // Operators --------------------------------------------------------------------------------

    /// Applies a binary operator.
    pub fn binary(&mut self, op: BinaryOp, left: &Value, right: &Value) -> Result {
        match op {
            BinaryOp::Is => return Ok(Value::Bool(left.is(right))),
            BinaryOp::IsNot => return Ok(Value::Bool(!left.is(right))),
            BinaryOp::In => return self.contains(right, left).map(Value::Bool),
            BinaryOp::NotIn => return Ok(Value::Bool(!self.contains(right, left)?)),
            _ if op.is_comparison() => return self.compare(op, left, right).map(Value::Bool),
            _ => {}
        }
        if let (Some(a), Some(b)) = (left.number(), right.number())
            && let Some(value) = arithmetic(op, &a, &b)?
        {
            return Ok(bool_result(op, left, right, value));
        }
        let value = match (op, left, right) {
            (BinaryOp::Add, Value::Str(a), Value::Str(b)) => {
                let mut text = String::with_capacity(a.len() + b.len());
                text.push_str(a);
                text.push_str(b);
                Some(Value::str(text))
            }
            (BinaryOp::Add, Value::List(a), Value::List(b)) => {
                let mut items = a.borrow().clone();
                items.extend(b.borrow().iter().cloned());
                Some(Value::list(items))
            }
            (BinaryOp::Add, Value::Tuple(a), Value::Tuple(b)) => {
                Some(Value::tuple(a.iter().chain(b.iter()).cloned().collect()))
            }
            (BinaryOp::Add, Value::Bytes(a), Value::Bytes(b)) => {
                Some(bytes::value([&***a, &***b].concat()))
            }
            (_, Value::Moment(_), _) | (_, _, Value::Moment(_)) => {
                datetime::arithmetic(op, left, right)?
            }
            (BinaryOp::Mul, Value::Int(count), items)
            | (BinaryOp::Mul, items, Value::Int(count)) => repeat(items, *count)?,
            (BinaryOp::Mul, Value::Str(_) | Value::List(_) | Value::Tuple(_), Value::Big(_))
            | (BinaryOp::Mul, Value::Big(_), Value::Str(_) | Value::List(_) | Value::Tuple(_)) => {
                return Err(raise("OverflowError", "repeated value is too large"));
            }
            (BinaryOp::Mul, Value::Bool(count), items)
            | (BinaryOp::Mul, items, Value::Bool(count)) => repeat(items, i64::from(*count))?,
            // Text formats its right side first, even when that is a user object.
            (BinaryOp::Mod, Value::Str(template), values) => Some(Value::str(percent::format(
                self,
                template,
                values,
                Missing::Raise,
            )?)),
            (BinaryOp::BitOr, Value::Dict(a), Value::Dict(b)) => {
                let mut merged = a.borrow().clone();
                for (key, value) in b.borrow().iter() {
                    merged.insert(key.clone(), value.clone())?;
                }
                Some(Value::dict(merged))
            }
            (BinaryOp::BitOr, left, right) if let Some(value) = shape::union(left, right) => {
                Some(value)
            }
            (_, Value::Set(a), Value::Set(b)) => set_operation(op, &a.borrow(), &b.borrow())?,
            _ => None,
        };
        if let Some(value) = value {
            return Ok(value);
        }
        if let Some((name, reflected)) = method_names(op) {
            if let Some(function) = class_method(left, name) {
                return self.call(&function, vec![left.clone(), right.clone()]);
            }
            if let Some(function) = class_method(right, reflected) {
                return self.call(&function, vec![right.clone(), left.clone()]);
            }
        }
        Err(type_error(format!(
            "unsupported operand types for `{}`: `{}` and `{}`",
            op.symbol(),
            left.type_name(),
            right.type_name()
        )))
    }

    /// Applies `+=`, changing lists and unshared strings in place.
    pub fn add_assign(&mut self, target: &mut Value, value: &Value) -> Result<()> {
        match (&mut *target, value) {
            (Value::Int(a), Value::Int(b)) if let Some(sum) = a.checked_add(*b) => *a = sum,
            (Value::Float(a), Value::Float(b)) => *a += b,
            (Value::Str(a), Value::Str(b)) => {
                if let Some(text) = Rc::get_mut(a) {
                    text.push_str(b);
                } else {
                    *target = self.binary(BinaryOp::Add, target, value)?;
                }
            }
            (Value::List(items), value) => {
                let added = self.collect(value)?;
                items.borrow_mut().extend(added);
            }
            _ => {
                if let Some(function) = class_method(target, "__iadd__") {
                    *target = self.call(&function, vec![target.clone(), value.clone()])?;
                } else {
                    *target = self.binary(BinaryOp::Add, target, value)?;
                }
            }
        }
        Ok(())
    }

    /// Applies a unary operator.
    pub fn unary(&mut self, op: UnaryOp, value: &Value) -> Result {
        if op == UnaryOp::Not {
            return Ok(Value::Bool(!self.truthy(value)?));
        }
        let zero = Number::Int(0);
        match (op, value.number()) {
            (UnaryOp::Minus, Some(Number::Float(number))) => return Ok(Value::Float(-number)),
            (UnaryOp::Minus, Some(number)) => {
                if let Some(value) = arithmetic(BinaryOp::Sub, &zero, &number)? {
                    return Ok(value);
                }
            }
            (UnaryOp::Plus, Some(Number::Int(number))) => return Ok(Value::Int(number)),
            (UnaryOp::Plus, Some(_)) => return Ok(value.clone()),
            (UnaryOp::Invert, Some(number)) if !matches!(number, Number::Float(_)) => {
                if let Some(value) = arithmetic(BinaryOp::Sub, &Number::Int(-1), &number)? {
                    return Ok(value);
                }
            }
            _ => {}
        }
        if let Value::Moment(moment) = value
            && let Some(negative) = datetime::negate(moment)
        {
            match op {
                UnaryOp::Minus => return Ok(negative),
                UnaryOp::Plus => return Ok(value.clone()),
                _ => {}
            }
        }
        let (symbol, name) = match op {
            UnaryOp::Minus => ("-", "__neg__"),
            UnaryOp::Plus => ("+", "__pos__"),
            _ => ("~", "__invert__"),
        };
        if let Some(function) = class_method(value, name) {
            return self.call(&function, vec![value.clone()]);
        }
        Err(type_error(format!(
            "bad operand type for unary `{symbol}`: `{}`",
            value.type_name()
        )))
    }

    /// Returns the truth of a value, honoring `__bool__` and `__len__`.
    pub fn truthy(&mut self, value: &Value) -> Result<bool> {
        if matches!(value, Value::Instance(_)) {
            if let Some(function) = class_method(value, "__bool__") {
                let result = self.call(&function, vec![value.clone()])?;
                return match result {
                    Value::Bool(value) => Ok(value),
                    other => Err(type_error(format!(
                        "`__bool__` must return bool, found `{}`",
                        other.type_name()
                    ))),
                };
            }
            if class_method(value, "__len__").is_some() {
                return Ok(self.length(value)? != 0);
            }
        }
        Ok(value.is_truthy())
    }

    /// Returns the length of a value.
    pub fn length(&mut self, value: &Value) -> Result<i64> {
        let length = match value {
            Value::Str(text) => text.char_count(),
            Value::Bytes(bytes) => bytes.len(),
            Value::List(items) => items.borrow().len(),
            Value::Tuple(items) => items.len(),
            Value::Dict(items) | Value::Set(items) => items.borrow().len(),
            Value::Range(range) => return Ok(range.len()),
            value => {
                if let Some(function) = class_method(value, "__len__") {
                    return match self.call(&function, vec![value.clone()])? {
                        Value::Int(length) if length >= 0 => Ok(length),
                        _ => Err(value_error("`__len__` must return a non-negative int")),
                    };
                }
                return Err(type_error(format!(
                    "object of type `{}` has no len()",
                    value.type_name()
                )));
            }
        };
        Ok(i64::try_from(length).unwrap_or(i64::MAX))
    }

    /// Compares two values with a comparison operator.
    pub fn compare(&mut self, op: BinaryOp, left: &Value, right: &Value) -> Result<bool> {
        match op {
            BinaryOp::Eq => return self.equal(left, right),
            BinaryOp::NotEq => {
                if let Some(function) = class_method(left, "__ne__") {
                    let result = self.call(&function, vec![left.clone(), right.clone()])?;
                    return self.truthy(&result);
                }
                return Ok(!self.equal(left, right)?);
            }
            _ => {}
        }
        let holds = |ordering: Ordering| match op {
            BinaryOp::Lt => ordering.is_lt(),
            BinaryOp::LtEq => ordering.is_le(),
            BinaryOp::Gt => ordering.is_gt(),
            _ => ordering.is_ge(),
        };
        if let (Some(a), Some(b)) = (left.number(), right.number()) {
            // NaN is not ordered, so every comparison with it is false.
            return Ok(a.compare(&b).is_some_and(holds));
        }
        match (left, right) {
            (Value::Str(a), Value::Str(b)) => return Ok(holds((***a).cmp(&***b))),
            (Value::Bytes(a), Value::Bytes(b)) => return Ok(holds(a.cmp(b))),
            (Value::Moment(a), Value::Moment(b)) => {
                let ordering = datetime::order(a, b);
                return ordering.map(holds).ok_or_else(|| datetime::no_order(a, b));
            }
            (Value::List(a), Value::List(b)) => {
                let (a, b) = (a.borrow().clone(), b.borrow().clone());
                return self.compare_items(op, &a, &b);
            }
            (Value::Tuple(a), Value::Tuple(b)) => return self.compare_items(op, a, b),
            (Value::Set(a), Value::Set(b)) => {
                let (a, b) = (a.borrow(), b.borrow());
                let (small, large) = if matches!(op, BinaryOp::Lt | BinaryOp::LtEq) {
                    (&a, &b)
                } else {
                    (&b, &a)
                };
                let strict = matches!(op, BinaryOp::Lt | BinaryOp::Gt);
                let subset = small
                    .iter()
                    .all(|(key, _)| large.contains(key).is_ok_and(|found| found));
                return Ok(subset && (!strict || small.len() < large.len()));
            }
            _ => {}
        }
        let (name, reflected) = match op {
            BinaryOp::Lt => ("__lt__", "__gt__"),
            BinaryOp::LtEq => ("__le__", "__ge__"),
            BinaryOp::Gt => ("__gt__", "__lt__"),
            _ => ("__ge__", "__le__"),
        };
        for (name, a, b) in [(name, left, right), (reflected, right, left)] {
            if let Some(function) = class_method(a, name) {
                let result = self.call(&function, vec![a.clone(), b.clone()])?;
                return self.truthy(&result);
            }
        }
        Err(type_error(format!(
            "cannot compare `{}` and `{}`",
            left.type_name(),
            right.type_name()
        )))
    }

    fn compare_items(&mut self, op: BinaryOp, left: &[Value], right: &[Value]) -> Result<bool> {
        for (a, b) in left.iter().zip(right) {
            if !self.equal(a, b)? {
                return self.compare(op, a, b);
            }
        }
        Ok(match op {
            BinaryOp::Lt => left.len() < right.len(),
            BinaryOp::LtEq => left.len() <= right.len(),
            BinaryOp::Gt => left.len() > right.len(),
            _ => left.len() >= right.len(),
        })
    }

    /// Returns whether two values are equal, honoring `__eq__`.
    pub fn equal(&mut self, left: &Value, right: &Value) -> Result<bool> {
        match (left, right) {
            (Value::Instance(_), _) | (_, Value::Instance(_)) => {
                for (a, b) in [(left, right), (right, left)] {
                    if let Some(function) = class_method(a, "__eq__") {
                        let result = self.call(&function, vec![a.clone(), b.clone()])?;
                        return self.truthy(&result);
                    }
                }
                Ok(left.is(right))
            }
            (Value::List(a), Value::List(b)) if !Rc::ptr_eq(a, b) => {
                let (a, b) = (a.borrow().clone(), b.borrow().clone());
                self.equal_items(&a, &b)
            }
            (Value::Dict(a), Value::Dict(b)) if !Rc::ptr_eq(a, b) => {
                let (a, b) = (a.borrow().clone(), b.borrow().clone());
                if a.len() != b.len() {
                    return Ok(false);
                }
                let mut left = Vec::with_capacity(a.len());
                let mut right = Vec::with_capacity(a.len());
                for (key, value) in a.iter() {
                    let Some(other) = b.get(key)? else {
                        return Ok(false);
                    };
                    left.push(value.clone());
                    right.push(other.clone());
                }
                self.equal_items(&left, &right)
            }
            (Value::Tuple(a), Value::Tuple(b)) if !Rc::ptr_eq(a, b) => self.equal_items(a, b),
            _ => Ok(left.equals(right)),
        }
    }

    fn equal_items(&mut self, left: &[Value], right: &[Value]) -> Result<bool> {
        if left.len() != right.len() {
            return Ok(false);
        }
        if self.comparing >= MAX_COMPARE_DEPTH {
            return Err(raise(
                "RecursionError",
                "values are nested too deeply to compare",
            ));
        }
        self.comparing += 1;
        let mut result = Ok(true);
        for (a, b) in left.iter().zip(right) {
            result = self.equal(a, b);
            if !matches!(result, Ok(true)) {
                break;
            }
        }
        self.comparing -= 1;
        result
    }

    /// Implements `item in container`.
    pub fn contains(&mut self, container: &Value, item: &Value) -> Result<bool> {
        match container {
            Value::Dict(items) | Value::Set(items) => items.borrow().contains(item),
            Value::Str(text) => match item {
                Value::Str(part) => Ok(text.contains(&***part)),
                other => Err(type_error(format!(
                    "`in <str>` requires a str, found `{}`",
                    other.type_name()
                ))),
            },
            Value::Bytes(value) => bytes::contains(value, item),
            Value::Range(range) => Ok(match item.number() {
                Some(Number::Int(value)) => in_range(range, value),
                _ => false,
            }),
            Value::Instance(_) if let Some(function) = class_method(container, "__contains__") => {
                let result = self.call(&function, vec![container.clone(), item.clone()])?;
                self.truthy(&result)
            }
            _ => {
                let iterator = self.iterator(container)?;
                while let Some(value) = self.next(&iterator)? {
                    if self.equal(&value, item)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
        }
    }

    // Indexing ---------------------------------------------------------------------------------

    /// Implements `target[index]`.
    pub fn index(&mut self, target: &Value, index: &Value) -> Result {
        if let Value::Slice(bounds) = index
            && !matches!(target, Value::Instance(_))
        {
            return slice(target, bounds);
        }
        match target {
            Value::List(items) => {
                let items = items.borrow();
                let index = position(index, items.len(), "list")?;
                Ok(items[index].clone())
            }
            Value::Tuple(items) => {
                let index = position(index, items.len(), "tuple")?;
                Ok(items[index].clone())
            }
            Value::Dict(items) => {
                let found = items.borrow().get(index)?.cloned();
                found.ok_or_else(|| self.key_error(index))
            }
            Value::Type(base) => shape::subscript(*base, index),
            Value::Str(text) => {
                let index = position(index, text.char_count(), "string")?;
                if text.is_ascii() {
                    return Ok(Value::str(&text[index..=index]));
                }
                Ok(Value::str(
                    text.chars()
                        .nth(index)
                        .map_or_else(String::new, String::from),
                ))
            }
            Value::Bytes(bytes) => {
                let index = position(index, bytes.len(), "bytes")?;
                Ok(Value::Int(bytes[index].into()))
            }
            Value::Range(range) => {
                let length = usize::try_from(range.len()).unwrap_or(0);
                let index = position(index, length, "range")?;
                let offset = i64::try_from(index).unwrap_or(0);
                Ok(Value::Int(range.start + offset * range.step))
            }
            Value::Instance(_) if let Some(function) = class_method(target, "__getitem__") => {
                self.call(&function, vec![target.clone(), index.clone()])
            }
            Value::Host(object) => object.subscript(index),
            _ => Err(type_error(format!(
                "cannot index `{}` with `{}`",
                target.type_name(),
                index.type_name()
            ))),
        }
    }

    /// Creates a `KeyError`.
    pub fn key_error(&self, key: &Value) -> Box<crate::error::Raise> {
        crate::error::Raise::object(self.new_exception("KeyError", vec![key.clone()]))
    }

    /// Implements `target[index] = value`.
    pub fn set_index(&mut self, target: &Value, index: &Value, value: &Value) -> Result<()> {
        match target {
            Value::List(items) => {
                let old = {
                    let mut items = items.borrow_mut();
                    let index = position(index, items.len(), "list")?;
                    std::mem::replace(&mut items[index], value.clone())
                };
                drop(old);
                Ok(())
            }
            Value::Dict(items) => {
                let old = items.borrow_mut().insert(index.clone(), value.clone())?;
                drop(old);
                Ok(())
            }
            Value::Instance(_) if let Some(function) = class_method(target, "__setitem__") => self
                .call(
                    &function,
                    vec![target.clone(), index.clone(), value.clone()],
                )
                .map(drop),
            _ => Err(type_error(format!(
                "cannot assign index on `{}` with `{}`",
                target.type_name(),
                index.type_name()
            ))),
        }
    }

    /// Implements `del target[index]`.
    pub fn del_index(&mut self, target: &Value, index: &Value) -> Result<()> {
        match target {
            Value::List(items) => {
                let removed = {
                    let mut items = items.borrow_mut();
                    let index = position(index, items.len(), "list")?;
                    items.remove(index)
                };
                drop(removed);
                Ok(())
            }
            Value::Dict(items) => {
                let removed = items.borrow_mut().remove(index)?;
                removed.map(drop).ok_or_else(|| self.key_error(index))
            }
            Value::Instance(_) if let Some(function) = class_method(target, "__delitem__") => self
                .call(&function, vec![target.clone(), index.clone()])
                .map(drop),
            _ => Err(type_error(format!(
                "cannot delete an index of `{}`",
                target.type_name()
            ))),
        }
    }

    // Attributes -------------------------------------------------------------------------------

    /// Reads an attribute.
    pub fn get_attr(&mut self, target: &Value, name: Sym) -> Result {
        let text = name.as_str();
        let found = match target {
            Value::Instance(instance) => return self.instance_attr(target, instance, name),
            Value::Class(class) => match class.lookup_sym(name) {
                Some(Value::Descriptor(descriptor)) => Some(match descriptor.kind {
                    DescriptorKind::Static => descriptor.function.clone(),
                    DescriptorKind::Class => {
                        bind_method(target.clone(), descriptor.function.clone())
                    }
                    DescriptorKind::Property => Value::Descriptor(descriptor),
                }),
                Some(value) => Some(value),
                None if text == "__init__" => Some(Value::Native(&crate::builtins::INIT)),
                None => None,
            },
            Value::Super(proxy) => return self.super_attr(&proxy.receiver, &proxy.owner, name),
            Value::Module(module) => self.module_attr(module, name),
            Value::Host(object) => return http::attribute(self, object, text),
            Value::Type(kind) => {
                let own = match (kind, kind.moment()) {
                    (_, Some(kind)) => datetime::static_attribute(kind, text),
                    _ => static_attribute(*kind, text),
                };
                own.or_else(|| find_method(*kind, text).map(Value::Native))
            }
            Value::Moment(moment) if let Some(value) = datetime::field(moment, text) => Some(value),
            value => find_method(value.builtin_type(), text)
                .map(|native| bind_method(value.clone(), Value::Native(native))),
        };
        if let Some(value) = found {
            return Ok(value);
        }
        match (text, target) {
            ("__name__", Value::Class(class)) => Ok(Value::str(class.name.as_str())),
            ("__name__", Value::Type(kind)) => Ok(Value::str(kind.name())),
            ("__name__", Value::Function(function)) => Ok(Value::str(function.code.name())),
            ("__name__", Value::Native(native)) => Ok(Value::str(native.name)),
            ("__name__", Value::Module(module)) => Ok(Value::str(module.name.as_str())),
            ("__class__", value) => Ok(type_of(value)),
            (_, Value::Module(module)) => Err(raise(
                "AttributeError",
                format!("module `{}` has no attribute `{text}`", module.name),
            )),
            (_, Value::Class(class)) => Err(raise(
                "AttributeError",
                format!("class `{}` has no attribute `{text}`", class.name),
            )),
            _ => Err(no_attribute(target, text)),
        }
    }

    fn instance_attr(&mut self, target: &Value, instance: &Instance, name: Sym) -> Result {
        if let Some(value) = instance.field(name) {
            return Ok(value);
        }
        if let Some(member) = instance.class.lookup_sym(name) {
            return self.bind_member(target, &instance.class, member);
        }
        match name.as_str() {
            "__class__" => return Ok(Value::Class(Rc::clone(&instance.class))),
            "message" if instance.class.is_exception => {
                return self.str(target).map(Value::str);
            }
            "code" if instance.class.inherits_name("SystemExit") => {
                let args = instance.field(Sym::new("args"));
                return Ok(match args {
                    Some(Value::Tuple(args)) => crate::system::exit_code(&args),
                    _ => Value::None,
                });
            }
            "__init__" => {
                return Ok(bind_method(
                    target.clone(),
                    Value::Native(&crate::builtins::INIT),
                ));
            }
            _ => {}
        }
        if let Some(function) = instance.class.lookup("__getattr__") {
            return self.call(&function, vec![target.clone(), Value::str(name.as_str())]);
        }
        Err(no_attribute(target, name.as_str()))
    }

    fn bind_member(&mut self, receiver: &Value, class: &Rc<Class>, member: Value) -> Result {
        match member {
            Value::Function(_) => Ok(bind_method(receiver.clone(), member)),
            Value::Descriptor(descriptor) => match descriptor.kind {
                DescriptorKind::Static => Ok(descriptor.function.clone()),
                DescriptorKind::Class => Ok(bind_method(
                    Value::Class(Rc::clone(class)),
                    descriptor.function.clone(),
                )),
                DescriptorKind::Property => self.call(&descriptor.function, vec![receiver.clone()]),
            },
            value => Ok(value),
        }
    }

    fn super_attr(&mut self, receiver: &Value, owner: &Rc<Class>, name: Sym) -> Result {
        let class = match receiver {
            Value::Instance(instance) => Rc::clone(&instance.class),
            Value::Class(class) => Rc::clone(class),
            _ => return Err(type_error("super() requires a method call")),
        };
        // Continue after the defining class in the lookup order of the receiver.
        let skip = if class.id == owner.id {
            0
        } else {
            class
                .ancestors
                .iter()
                .position(|ancestor| ancestor.id == owner.id)
                .map_or(0, |index| index + 1)
        };
        let member = class.ancestors[skip..]
            .iter()
            .find_map(|ancestor| ancestor.members.borrow().get(&name).cloned());
        match member {
            Some(member) => self.bind_member(receiver, &class, member),
            None if name.as_str() == "__init__" => Ok(bind_method(
                receiver.clone(),
                Value::Native(&crate::builtins::INIT),
            )),
            None => Err(raise(
                "AttributeError",
                format!("super() has no attribute `{}`", name.as_str()),
            )),
        }
    }

    fn module_attr(&self, module: &ModuleObject, name: Sym) -> Option<Value> {
        match &module.kind {
            ModuleKind::Native(items) => items.get(name.as_str()).cloned(),
            ModuleKind::User(namespace) => {
                let slot = *self.namespaces[*namespace].slots.get(&name)?;
                match &self.globals[slot as usize] {
                    Value::Undef => None,
                    value => Some(value.clone()),
                }
            }
        }
    }

    /// Writes an attribute. Returns the field position of an instance.
    pub fn set_attr(&mut self, target: &Value, name: Sym, value: Value) -> Result<Option<usize>> {
        match target {
            Value::Instance(instance) => {
                let read_only = matches!(
                    instance.class.lookup_sym(name),
                    Some(Value::Descriptor(descriptor)) if descriptor.kind == DescriptorKind::Property
                );
                if read_only {
                    return Err(raise(
                        "AttributeError",
                        format!("property `{}` cannot be assigned", name.as_str()),
                    ));
                }
                if instance.class.guarded.get() {
                    if instance.class.frozen.get() {
                        return Err(frozen("assign to", name));
                    }
                    check_field(&instance.class, name, &value)?;
                }
                Ok(Some(self.add_field(instance, name, value)))
            }
            Value::Class(class) => {
                check_field(class, name, &value)?;
                self.set_member(class, name, value);
                Ok(None)
            }
            other => Err(type_error(format!(
                "cannot set attribute on `{}`",
                other.type_name()
            ))),
        }
    }

    /// Deletes an instance field.
    pub fn del_attr(target: &Value, name: Sym) -> Result<()> {
        if let Value::Instance(instance) = target
            && instance.field(name).is_some()
        {
            if instance.class.frozen.get() {
                return Err(frozen("delete", name));
            }
            instance.set_field(name, Value::Undef);
            return Ok(());
        }
        Err(no_attribute(target, name.as_str()))
    }

    /// Describes a failed `assert` of a test: the message, then pairs of a text and its value.
    pub fn assert_values(&mut self, equality: bool, values: &[Value]) -> Result<Box<Raise>> {
        let message = self.str(&values[0])?;
        let mut raised = raise("AssertionError", message);
        for [name, value] in values[1..].as_chunks().0 {
            let name = self.str(name)?;
            if !name.is_empty() {
                let value = shorten(self.repr(value)?);
                let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
                if name != value {
                    raised.notes.push(format!("{name} is {value}"));
                }
            }
        }
        if equality && let [_, _, left, _, right] = values {
            let mut path = String::new();
            let found = self.difference(left, right, &mut path)?;
            if let Some(found) = found.filter(|_| !path.is_empty()) {
                raised
                    .notes
                    .push(format!("first difference at {path}: {found}"));
            } else if let Some(found) = lengths(left, right) {
                raised.notes.push(found);
            }
        }
        Ok(raised)
    }

    /// Finds the first place where two values differ, and describes both sides.
    fn difference(
        &mut self,
        left: &Value,
        right: &Value,
        path: &mut String,
    ) -> Result<Option<String>> {
        if self.equal(left, right)? {
            return Ok(None);
        }
        let pairs: Vec<(String, Value, Value)> = match (left, right) {
            (Value::List(a), Value::List(b)) => index_pairs(&a.borrow(), &b.borrow()),
            (Value::Tuple(a), Value::Tuple(b)) => index_pairs(a, b),
            (Value::Dict(a), Value::Dict(b)) => {
                let (a, b) = (a.borrow().clone(), b.borrow().clone());
                let mut pairs = Vec::new();
                for (key, value) in a.iter() {
                    if let Some(other) = b.get(key)? {
                        let key = self.repr(key)?;
                        pairs.push((format!("[{key}]"), value.clone(), other.clone()));
                    }
                }
                pairs
            }
            (Value::Instance(a), Value::Instance(b)) if a.class.id == b.class.id => {
                let data = a.class.data().unwrap_or_default();
                data.iter()
                    .filter_map(|field| {
                        let name = Sym::new(&field.name);
                        Some((format!(".{}", field.name), a.field(name)?, b.field(name)?))
                    })
                    .collect()
            }
            _ => Vec::new(),
        };
        for (step, left, right) in pairs {
            let length = path.len();
            path.push_str(&step);
            if let Some(found) = self.difference(&left, &right, path)? {
                return Ok(Some(found));
            }
            path.truncate(length);
        }
        if let Some(found) = lengths(left, right) {
            return Ok(Some(found));
        }
        let (left, right) = (shorten(self.repr(left)?), shorten(self.repr(right)?));
        Ok(Some(format!("{left} and {right}")))
    }

    // Iteration --------------------------------------------------------------------------------

    /// Creates an iterator value.
    pub fn get_iter(&mut self, value: &Value) -> Result {
        Ok(Value::iter(match value {
            Value::Range(range) => range_iter(range),
            Value::List(items) => Iter::List(Rc::clone(items), 0),
            Value::Tuple(items) => Iter::Tuple(Rc::clone(items), 0),
            Value::Str(text) => Iter::Str(Rc::clone(text), 0),
            Value::Bytes(bytes) => Iter::Bytes(Rc::clone(bytes), 0),
            Value::Dict(items) | Value::Set(items) => {
                let length = items.borrow().len();
                Iter::Keys(Rc::clone(items), 0, length)
            }
            Value::Iter(_) => return Ok(value.clone()),
            Value::Host(object) => {
                let file = object.file().ok_or_else(|| not_iterable(value))?;
                file.ensure_open()?;
                Iter::Object(value.clone())
            }
            Value::Instance(_) => {
                if let Some(function) = class_method(value, "__iter__") {
                    let iterator = self.call(&function, vec![value.clone()])?;
                    if class_method(&iterator, "__next__").is_some() {
                        Iter::Object(iterator)
                    } else if matches!(iterator, Value::Instance(_)) {
                        return Err(type_error("`__iter__` must return an iterator"));
                    } else {
                        return self.get_iter(&iterator);
                    }
                } else if class_method(value, "__next__").is_some() {
                    Iter::Object(value.clone())
                } else {
                    return Err(not_iterable(value));
                }
            }
            _ => return Err(not_iterable(value)),
        }))
    }

    /// Creates an iterator for native code.
    pub fn iterator(&mut self, value: &Value) -> Result<Rc<RefCell<Iter>>> {
        match self.get_iter(value)? {
            Value::Iter(iterator) => Ok(iterator),
            _ => Err(not_iterable(value)),
        }
    }

    /// Advances an iterator.
    pub fn next(&mut self, iterator: &Rc<RefCell<Iter>>) -> Result<Option<Value>> {
        let mut state = iterator
            .try_borrow_mut()
            .map_err(|_| value_error("iterator is already running"))?;
        Ok(match &mut *state {
            Iter::Range {
                next,
                remaining,
                step,
            } => {
                if *remaining <= 0 {
                    return Ok(None);
                }
                let value = *next;
                *remaining -= 1;
                *next = next.wrapping_add(*step);
                Some(Value::Int(value))
            }
            Iter::List(items, index) => {
                let item = items.borrow().get(*index).cloned();
                *index += usize::from(item.is_some());
                item
            }
            Iter::Tuple(items, index) => {
                let item = items.get(*index).cloned();
                *index += 1;
                item
            }
            Iter::Str(text, offset) => {
                let next = text[*offset..].chars().next();
                *offset += next.map_or(0, char::len_utf8);
                next.map(Value::str)
            }
            Iter::Bytes(bytes, index) => {
                let byte = bytes.get(*index).map(|byte| Value::Int((*byte).into()));
                *index += 1;
                byte
            }
            Iter::Keys(items, position, length) => {
                let items = items.borrow();
                if items.len() != *length {
                    return Err(raise(
                        "RuntimeError",
                        "container changed size during iteration",
                    ));
                }
                items.key_from(*position).map(|(key, next)| {
                    *position = next;
                    key
                })
            }
            Iter::Enumerate(inner, index) => {
                let Value::Iter(inner) = inner else {
                    return Ok(None);
                };
                let item = self.next(inner)?;
                item.map(|item| {
                    *index += 1;
                    Value::tuple(vec![Value::Int(*index - 1), item])
                })
            }
            Iter::Zip(inners) => self.next_row(inners)?.map(Value::tuple),
            Iter::Map(function, inners) => match self.next_row(inners)? {
                Some(args) => Some(self.call(function, args)?),
                None => None,
            },
            Iter::Filter(function, inner) => {
                let Value::Iter(inner) = inner else {
                    return Ok(None);
                };
                while let Some(item) = self.next(inner)? {
                    let keep = if matches!(function, Value::None) {
                        self.truthy(&item)?
                    } else {
                        let result = self.call(function, vec![item.clone()])?;
                        self.truthy(&result)?
                    };
                    if keep {
                        return Ok(Some(item));
                    }
                }
                None
            }
            Iter::Object(object) => {
                let object = object.clone();
                match self.call_method(&object, "__next__", Vec::new()) {
                    Ok(value) => Some(value),
                    Err(raised) if is_stop(&raised.raised) => None,
                    Err(raised) => return Err(raised),
                }
            }
        })
    }

    fn next_row(&mut self, iterators: &[Value]) -> Result<Option<Vec<Value>>> {
        if iterators.is_empty() {
            return Ok(None);
        }
        let mut row = Vec::with_capacity(iterators.len());
        for iterator in iterators {
            let Value::Iter(iterator) = iterator else {
                return Ok(None);
            };
            match self.next(iterator)? {
                Some(item) => row.push(item),
                None => return Ok(None),
            }
        }
        Ok(Some(row))
    }

    /// Collects every item of an iterable.
    pub fn collect(&mut self, value: &Value) -> Result<Vec<Value>> {
        match value {
            Value::List(items) => return Ok(items.borrow().clone()),
            Value::Tuple(items) => return Ok(items.as_ref().clone()),
            _ => {}
        }
        let iterator = self.iterator(value)?;
        let mut items = Vec::new();
        while let Some(item) = self.next(&iterator)? {
            items.push(item);
        }
        Ok(items)
    }

    /// Collects exactly `count` items.
    pub fn unpack(&mut self, value: &Value, count: usize) -> Result<Vec<Value>> {
        let items = self.collect(value)?;
        if items.len() == count {
            return Ok(items);
        }
        Err(value_error(format!(
            "expected {count} values to unpack, got {}",
            items.len()
        )))
    }

    // Text -------------------------------------------------------------------------------------

    /// Text used by `print` and `str`.
    pub fn str(&mut self, value: &Value) -> Result<String> {
        match value {
            Value::Str(text) => Ok(text.to_string()),
            Value::Moment(moment) => Ok(moment.text()),
            Value::Instance(instance) => {
                if let Some(function) = class_method(value, "__str__") {
                    return self.call_text(&function, value);
                }
                if !instance.class.is_exception || class_method(value, "__repr__").is_some() {
                    return self.repr(value);
                }
                match instance.field(Sym::new("args")) {
                    Some(Value::Tuple(args)) => match args.as_slice() {
                        [] => Ok(String::new()),
                        [key] if instance.class.inherits_name("KeyError") => self.repr(key),
                        [message] => self.str(message),
                        _ => self.repr(&Value::Tuple(args)),
                    },
                    _ => Ok(String::new()),
                }
            }
            value => self.repr(value),
        }
    }

    fn call_text(&mut self, function: &Value, value: &Value) -> Result<String> {
        match self.call(function, vec![value.clone()])? {
            Value::Str(text) => Ok(text.to_string()),
            other => Err(type_error(format!(
                "text conversion must return str, found `{}`",
                other.type_name()
            ))),
        }
    }

    /// Text used inside containers and by `repr`.
    pub fn repr(&mut self, value: &Value) -> Result<String> {
        let mut out = String::new();
        self.write_repr(&mut out, value)?;
        Ok(out)
    }

    fn write_repr(&mut self, out: &mut String, value: &Value) -> Result<()> {
        match value {
            Value::Undef | Value::None | Value::Cell(_) => out.push_str("None"),
            Value::Bool(true) => out.push_str("True"),
            Value::Bool(false) => out.push_str("False"),
            Value::Int(number) => out.push_str(&number.to_string()),
            Value::Big(number) => out.push_str(&number.to_string()),
            Value::Float(number) => out.push_str(&float_repr(*number)),
            Value::Str(text) => out.push_str(&str_repr(text)),
            Value::Bytes(bytes) => out.push_str(&bytes::repr(bytes)),
            Value::Moment(moment) => out.push_str(&moment.repr()),
            Value::List(items) => {
                let address = Rc::as_ptr(items).addr();
                let items = items.borrow().clone();
                self.write_items(out, address, ("[", "]"), &items)?;
            }
            Value::Tuple(items) => {
                let close = if items.len() == 1 { ",)" } else { ")" };
                self.write_items(out, Rc::as_ptr(items).addr(), ("(", close), items)?;
            }
            Value::Set(items) => {
                let keys: Vec<Value> = items.borrow().iter().map(|(key, _)| key.clone()).collect();
                if keys.is_empty() {
                    out.push_str("set()");
                } else {
                    self.write_items(out, Rc::as_ptr(items).addr(), ("{", "}"), &keys)?;
                }
            }
            Value::Dict(items) => self.write_dict(out, items)?,
            Value::Range(range) => {
                out.push_str(&format!("range({}, {}", range.start, range.stop));
                if range.step != 1 {
                    out.push_str(&format!(", {}", range.step));
                }
                out.push(')');
            }
            Value::Slice(bounds) => {
                let items = bounds.to_vec();
                self.write_items(out, Rc::as_ptr(bounds).addr(), ("slice(", ")"), &items)?;
            }
            Value::Function(function) => {
                out.push_str(&format!("<function {}>", function.code.name()));
            }
            Value::Native(native) => {
                out.push_str(&format!("<built-in function {}>", native.name));
            }
            Value::Method(method) => {
                let name = match &method.function {
                    Value::Function(function) => function.code.name().to_string(),
                    Value::Native(native) => native.name.to_string(),
                    _ => "method".to_string(),
                };
                out.push_str(&format!("<bound method {name}>"));
            }
            Value::Type(kind) => {
                let module = kind.moment().map(|kind| format!("{}.", kind.module()));
                let module = module.unwrap_or_default();
                out.push_str(&format!("<class '{module}{}'>", kind.name()));
            }
            Value::Generic(_) => shape::write_type(out, value),
            Value::Class(class) => out.push_str(&format!("<class '{}'>", class.name)),
            Value::Instance(instance) => self.write_instance(out, value, instance)?,
            Value::Super(_) => out.push_str("<super>"),
            Value::Descriptor(_) => out.push_str("<descriptor>"),
            Value::Module(module) => out.push_str(&format!("<module '{}'>", module.name)),
            Value::Host(object) => out.push_str(&object.describe(self)?),
            Value::Iter(_) => out.push_str("<iterator>"),
        }
        Ok(())
    }

    fn write_instance(
        &mut self,
        out: &mut String,
        value: &Value,
        instance: &Instance,
    ) -> Result<()> {
        if let Some(function) = class_method(value, "__repr__") {
            out.push_str(&self.call_text(&function, value)?);
            return Ok(());
        }
        if !instance.class.is_exception {
            out.push_str(&format!("<{} object>", instance.class.name));
            return Ok(());
        }
        out.push_str(&instance.class.name);
        if let Some(Value::Tuple(args)) = instance.field(Sym::new("args")) {
            self.write_items(out, Rc::as_ptr(&args).addr(), ("(", ")"), &args)
        } else {
            out.push_str("()");
            Ok(())
        }
    }

    /// Enters a container. Returns false when it already is being printed.
    fn enter_print(&mut self, address: usize) -> Result<bool> {
        if self.printing.contains(&address) {
            return Ok(false);
        }
        if self.printing.len() >= MAX_PRINT_DEPTH {
            return Err(raise(
                "RecursionError",
                "value is nested too deeply to print",
            ));
        }
        self.printing.push(address);
        Ok(true)
    }

    fn write_items(
        &mut self,
        out: &mut String,
        address: usize,
        (open, close): (&str, &str),
        items: &[Value],
    ) -> Result<()> {
        if !self.enter_print(address)? {
            out.push_str("[...]");
            return Ok(());
        }
        out.push_str(open);
        let mut result = Ok(());
        for (index, item) in items.iter().enumerate() {
            if index > 0 {
                out.push_str(", ");
            }
            result = self.write_repr(out, item);
            if result.is_err() {
                break;
            }
        }
        self.printing.pop();
        out.push_str(close);
        result
    }

    fn write_dict(&mut self, out: &mut String, items: &Rc<RefCell<Dict>>) -> Result<()> {
        if !self.enter_print(Rc::as_ptr(items).addr())? {
            out.push_str("{...}");
            return Ok(());
        }
        let pairs: Vec<(Value, Value)> = items
            .borrow()
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        out.push('{');
        let mut result = Ok(());
        for (index, (key, value)) in pairs.iter().enumerate() {
            if index > 0 {
                out.push_str(", ");
            }
            result = self.write_repr(out, key).and_then(|()| {
                out.push_str(": ");
                self.write_repr(out, value)
            });
            if result.is_err() {
                break;
            }
        }
        self.printing.pop();
        out.push('}');
        result
    }
}

/// Type object of a value.
pub fn type_of(value: &Value) -> Value {
    match value {
        Value::Instance(instance) => Value::Class(Rc::clone(&instance.class)),
        value => Value::Type(value.builtin_type()),
    }
}

/// Finds a special method of an instance.
pub fn class_method(value: &Value, name: &str) -> Option<Value> {
    match value {
        Value::Instance(instance) => instance.class.lookup(name),
        _ => None,
    }
}

fn is_stop(raised: &Raised) -> bool {
    match raised {
        Raised::Object(Value::Instance(instance)) => instance.class.inherits_name("StopIteration"),
        Raised::Runtime { kind, .. } => *kind == "StopIteration",
        Raised::Object(_) => false,
    }
}

/// Keeps `bool` for bit operators on two bools.
fn bool_result(op: BinaryOp, left: &Value, right: &Value, value: Value) -> Value {
    match (left, right, &value) {
        (Value::Bool(_), Value::Bool(_), Value::Int(number))
            if matches!(op, BinaryOp::BitAnd | BinaryOp::BitOr | BinaryOp::BitXor) =>
        {
            Value::Bool(*number != 0)
        }
        _ => value,
    }
}

const fn method_names(op: BinaryOp) -> Option<(&'static str, &'static str)> {
    Some(match op {
        BinaryOp::Add => ("__add__", "__radd__"),
        BinaryOp::Sub => ("__sub__", "__rsub__"),
        BinaryOp::Mul => ("__mul__", "__rmul__"),
        BinaryOp::Div => ("__truediv__", "__rtruediv__"),
        BinaryOp::FloorDiv => ("__floordiv__", "__rfloordiv__"),
        BinaryOp::Mod => ("__mod__", "__rmod__"),
        BinaryOp::Pow => ("__pow__", "__rpow__"),
        BinaryOp::BitAnd => ("__and__", "__rand__"),
        BinaryOp::BitOr => ("__or__", "__ror__"),
        BinaryOp::BitXor => ("__xor__", "__rxor__"),
        BinaryOp::Shl => ("__lshift__", "__rlshift__"),
        BinaryOp::Shr => ("__rshift__", "__rrshift__"),
        _ => return None,
    })
}

fn repeat(items: &Value, count: i64) -> Result<Option<Value>> {
    let count = usize::try_from(count.max(0)).unwrap_or(usize::MAX);
    let length = match items {
        Value::Str(text) => text.len(),
        Value::Bytes(bytes) => bytes.len(),
        Value::List(items) => items.borrow().len(),
        Value::Tuple(items) => items.len(),
        _ => return Ok(None),
    };
    if length.saturating_mul(count) > MAX_REPEAT {
        return Err(raise("OverflowError", "repeated value is too large"));
    }
    let repeated = |items: &[Value]| {
        let mut out = Vec::with_capacity(items.len() * count);
        for _ in 0..count {
            out.extend_from_slice(items);
        }
        out
    };
    Ok(match items {
        Value::Str(text) => Some(Value::str(text.repeat(count))),
        Value::Bytes(value) => Some(bytes::value(value.repeat(count))),
        Value::List(items) => Some(Value::list(repeated(&items.borrow()))),
        Value::Tuple(items) => Some(Value::tuple(repeated(items))),
        _ => None,
    })
}

/// Applies `|`, `&`, `-`, or `^` to sets.
pub fn set_operation(op: BinaryOp, left: &Dict, right: &Dict) -> Result<Option<Value>> {
    let mut out = Dict::default();
    let (keep_left, keep_right): (fn(bool) -> bool, bool) = match op {
        BinaryOp::BitOr => (|_| true, true),
        BinaryOp::BitAnd => (|found| found, false),
        BinaryOp::Sub => (|found| !found, false),
        BinaryOp::BitXor => (|found| !found, true),
        _ => return Ok(None),
    };
    for (key, _) in left.iter() {
        if keep_left(right.contains(key)?) {
            out.insert(key.clone(), Value::None)?;
        }
    }
    if keep_right {
        for (key, _) in right.iter() {
            if op == BinaryOp::BitOr || !left.contains(key)? {
                out.insert(key.clone(), Value::None)?;
            }
        }
    }
    Ok(Some(Value::set(out)))
}

fn in_range(range: &Range, value: i64) -> bool {
    let inside = if range.step > 0 {
        (range.start..range.stop).contains(&value)
    } else {
        value <= range.start && value > range.stop
    };
    inside && (i128::from(value) - i128::from(range.start)) % i128::from(range.step) == 0
}

/// Converts an index value into a position, counting negative ones from the end.
pub fn position(index: &Value, length: usize, what: &str) -> Result<usize> {
    let Some(Number::Int(index)) = index.number() else {
        return Err(type_error(format!(
            "{what} indices must be integers, found `{}`",
            index.type_name()
        )));
    };
    let resolved = if index < 0 {
        usize::try_from(index.unsigned_abs())
            .ok()
            .and_then(|offset| length.checked_sub(offset))
    } else {
        usize::try_from(index).ok().filter(|index| *index < length)
    };
    resolved.ok_or_else(|| raise("IndexError", format!("{what} index out of range")))
}

fn slice(target: &Value, bounds: &[Value; 3]) -> Result {
    let length = match target {
        Value::Str(text) => text.char_count(),
        Value::Bytes(bytes) => bytes.len(),
        Value::List(items) => items.borrow().len(),
        Value::Tuple(items) => items.len(),
        _ => {
            return Err(type_error(format!("cannot slice `{}`", target.type_name())));
        }
    };
    let (start, step, count) = slice_positions(bounds, length)?;
    let pick = |items: &[Value]| -> Vec<Value> {
        if step == 1 {
            let start = usize::try_from(start).unwrap_or(0);
            return items[start..start + count].to_vec();
        }
        positions(start, step, count)
            .map(|index| items[index].clone())
            .collect()
    };
    Ok(match target {
        Value::List(items) => Value::list(pick(&items.borrow())),
        Value::Tuple(items) => Value::tuple(pick(items)),
        Value::Str(text) => Value::str(slice_text(text, start, step, count)),
        Value::Bytes(value) if step == 1 => {
            let start = usize::try_from(start).unwrap_or(0);
            bytes::value(value.slice(start..start + count))
        }
        Value::Bytes(value) => {
            let picked = positions(start, step, count).map(|index| value[index]);
            bytes::value(picked.collect::<Vec<u8>>())
        }
        _ => Value::None,
    })
}

fn slice_text(text: &Str, start: i64, step: i64, count: usize) -> String {
    if step == 1 {
        let start = usize::try_from(start).unwrap_or(0);
        if text.is_ascii() {
            return text[start..start + count].to_string();
        }
        return text.chars().skip(start).take(count).collect();
    }
    let chars: Vec<char> = text.chars().collect();
    positions(start, step, count)
        .map(|index| chars[index])
        .collect()
}

fn positions(start: i64, step: i64, count: usize) -> impl Iterator<Item = usize> {
    (0..count).map(move |index| {
        let offset = i64::try_from(index).unwrap_or(0).saturating_mul(step);
        usize::try_from(start.saturating_add(offset)).unwrap_or(0)
    })
}

/// Resolves slice bounds into a start, a step, and a count of items.
fn slice_positions(bounds: &[Value; 3], length: usize) -> Result<(i64, i64, usize)> {
    let length = i64::try_from(length).unwrap_or(i64::MAX);
    let integer = |value: &Value| match value.number() {
        Some(Number::Int(value)) => Ok(Some(value)),
        _ if matches!(value, Value::None) => Ok(None),
        _ => Err(type_error("slice bounds must be integers or None")),
    };
    let step = integer(&bounds[2])?.unwrap_or(1);
    if step == 0 {
        return Err(value_error("slice step cannot be zero"));
    }
    // A backward slice may stop before the first item, hence the `-1`.
    let (low, high) = if step > 0 {
        (0, length)
    } else {
        (-1, length - 1)
    };
    let clamp = |value: Option<i64>, default: i64| {
        value.map_or(default, |value| {
            let value = if value < 0 {
                value.saturating_add(length)
            } else {
                value
            };
            value.clamp(low, high)
        })
    };
    let (start, stop) = if step > 0 {
        (
            clamp(integer(&bounds[0])?, 0),
            clamp(integer(&bounds[1])?, length),
        )
    } else {
        (
            clamp(integer(&bounds[0])?, length - 1),
            clamp(integer(&bounds[1])?, -1),
        )
    };
    let count = Range { start, stop, step }.len();
    Ok((start, step, usize::try_from(count).unwrap_or(0)))
}

fn not_iterable(value: &Value) -> Box<crate::error::Raise> {
    type_error(format!("`{}` is not iterable", value.type_name()))
}

fn no_attribute(value: &Value, name: &str) -> Box<crate::error::Raise> {
    raise(
        "AttributeError",
        format!("`{}` object has no attribute `{name}`", value.type_name()),
    )
}

/// Checks a value before it is stored in a declared field.
pub fn check_field(class: &Class, name: Sym, value: &Value) -> Result<()> {
    match class.field_type(name) {
        Some(ty) if !matches_type(value, &ty) => Err(wrong_field(class, name, &ty, value)),
        _ => Ok(()),
    }
}

fn frozen(action: &str, name: Sym) -> Box<Raise> {
    raise(
        "FrozenInstanceError",
        format!("cannot {action} field '{}'", name.as_str()),
    )
}

fn index_pairs(left: &[Value], right: &[Value]) -> Vec<(String, Value, Value)> {
    let pairs = left.iter().zip(right).enumerate();
    pairs
        .map(|(index, (a, b))| (format!("[{index}]"), a.clone(), b.clone()))
        .collect()
}

/// Cuts a long text for an error message.
fn shorten(text: String) -> String {
    const LIMIT: usize = 200;
    match text.char_indices().nth(LIMIT) {
        Some((end, _)) => format!("{}...", &text[..end]),
        None => text,
    }
}

fn lengths(left: &Value, right: &Value) -> Option<String> {
    let length = |value: &Value| match value {
        Value::List(items) => Some(items.borrow().len()),
        Value::Tuple(items) => Some(items.len()),
        Value::Bytes(bytes) => Some(bytes.len()),
        Value::Dict(items) | Value::Set(items) => Some(items.borrow().len()),
        _ => None,
    };
    let (a, b) = (length(left)?, length(right)?);
    (a != b).then(|| format!("the lengths are {a} and {b}"))
}
