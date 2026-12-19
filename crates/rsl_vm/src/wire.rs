//! Values that can be copied between isolated workers.

use std::cell::RefCell;
use std::rc::Rc;

use rsl_diagnostics::{Diagnostic, ErrorCode, Span};

use crate::Value;

/// Plain data copied across a worker boundary.
#[derive(Clone, Debug)]
pub enum SendValue {
    /// Integer.
    Int(i64),
    /// Float.
    Float(f64),
    /// String.
    Str(String),
    /// Boolean.
    Bool(bool),
    /// None.
    None,
    /// List of sendable values.
    List(Vec<Self>),
    /// Dict of sendable values.
    Dict(Vec<(Self, Self)>),
}

/// Copies a runtime value into a sendable snapshot.
pub fn snapshot(value: &Value, span: Span) -> Result<SendValue, Diagnostic> {
    match value {
        Value::Int(value) => Ok(SendValue::Int(*value)),
        Value::Float(value) => Ok(SendValue::Float(*value)),
        Value::Str(value) => Ok(SendValue::Str(value.to_string())),
        Value::Bool(value) => Ok(SendValue::Bool(*value)),
        Value::None => Ok(SendValue::None),
        Value::List(items) => {
            let items = items
                .borrow()
                .iter()
                .map(|item| snapshot(item, span))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(SendValue::List(items))
        }
        Value::Dict(items) => {
            let items = items
                .borrow()
                .iter()
                .map(|(key, value)| Ok((snapshot(key, span)?, snapshot(value, span)?)))
                .collect::<Result<Vec<_>, Diagnostic>>()?;
            Ok(SendValue::Dict(items))
        }
        other => Err(Diagnostic::error(
            ErrorCode::TypeError,
            format!("cannot send `{}` to another worker", other.type_name()),
            span,
        )),
    }
}

/// Rebuilds a runtime value from a sendable snapshot.
#[must_use]
pub fn restore(value: SendValue) -> Value {
    match value {
        SendValue::Int(value) => Value::Int(value),
        SendValue::Float(value) => Value::Float(value),
        SendValue::Str(value) => Value::Str(Rc::from(value)),
        SendValue::Bool(value) => Value::Bool(value),
        SendValue::None => Value::None,
        SendValue::List(items) => Value::List(Rc::new(RefCell::new(
            items.into_iter().map(restore).collect(),
        ))),
        SendValue::Dict(items) => Value::Dict(Rc::new(RefCell::new(
            items
                .into_iter()
                .map(|(key, value)| (restore(key), restore(value)))
                .collect(),
        ))),
    }
}
