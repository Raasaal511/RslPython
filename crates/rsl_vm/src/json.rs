//! JSON encoding and decoding without intermediate trees.

use std::fmt;

use serde::de::{DeserializeSeed, Deserializer, Error as _, MapAccess, SeqAccess, Visitor};

use crate::dict::Dict;
use crate::error::{Result, type_error, value_error};
use crate::format::float_repr;
use crate::value::{BuiltinType, Sym, Value};

/// Containers that may be encoded inside each other.
const MAX_DEPTH: usize = 128;

/// Text style of encoded JSON.
#[derive(Clone, Copy)]
pub enum Style {
    /// No spaces.
    Compact,
    /// Spaces after `,` and `:`, as Python writes it.
    Spaced,
    /// One item on each line with this indentation.
    Indented(usize),
}

/// Encodes a value.
pub fn encode(value: &Value, style: Style) -> Result<String> {
    let mut out = String::new();
    write(&mut out, value, style, 0)?;
    Ok(out)
}

fn write(out: &mut String, value: &Value, style: Style, depth: usize) -> Result<()> {
    if depth > MAX_DEPTH {
        return Err(value_error("value is nested too deeply or contains itself"));
    }
    match value {
        Value::None => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Int(number) => out.push_str(&number.to_string()),
        Value::Big(number) => out.push_str(&number.to_string()),
        Value::Float(number) if number.is_finite() => out.push_str(&float_repr(*number)),
        Value::Float(_) => return Err(value_error("cannot encode non-finite float as JSON")),
        Value::Str(text) => write_text(out, text),
        Value::Moment(moment) if let Some(text) = moment.iso() => write_text(out, &text),
        Value::List(items) => write_items(out, &items.borrow(), style, depth)?,
        Value::Tuple(items) => write_items(out, items, style, depth)?,
        Value::Dict(items) => {
            let items = items.borrow();
            out.push('{');
            for (index, (key, value)) in items.iter().enumerate() {
                separate(out, index, style, depth + 1);
                match key {
                    Value::Str(text) => write_text(out, text),
                    Value::Moment(moment) if let Some(text) = moment.iso() => {
                        write_text(out, &text);
                    }
                    Value::Int(_)
                    | Value::Big(_)
                    | Value::Float(_)
                    | Value::Bool(_)
                    | Value::None => {
                        out.push('"');
                        write(out, key, style, depth + 1)?;
                        out.push('"');
                    }
                    other => {
                        return Err(type_error(format!(
                            "JSON object keys cannot be `{}`",
                            other.type_name()
                        )));
                    }
                }
                out.push(':');
                if !matches!(style, Style::Compact) {
                    out.push(' ');
                }
                write(out, value, style, depth + 1)?;
            }
            close(out, items.is_empty(), style, depth);
            out.push('}');
        }
        Value::Instance(instance) if let Some(data) = instance.class.data() => {
            out.push('{');
            for (index, field) in data.iter().enumerate() {
                separate(out, index, style, depth + 1);
                write_text(out, &field.name);
                out.push(':');
                if !matches!(style, Style::Compact) {
                    out.push(' ');
                }
                let Some(value) = instance.field(Sym::new(&field.name)) else {
                    let name = &field.name;
                    return Err(value_error(format!("field `{name}` is not set")));
                };
                write(out, &value, style, depth + 1)?;
            }
            close(out, data.is_empty(), style, depth);
            out.push('}');
        }
        other => {
            let hint = match other.builtin_type() {
                BuiltinType::Bytes => ", use `decode()` or the module `base64`",
                BuiltinType::TimeDelta => ", use `total_seconds()`",
                _ => "",
            };
            return Err(type_error(format!(
                "cannot encode `{}` as JSON{hint}",
                other.type_name()
            )));
        }
    }
    Ok(())
}

fn write_items(out: &mut String, items: &[Value], style: Style, depth: usize) -> Result<()> {
    out.push('[');
    for (index, item) in items.iter().enumerate() {
        separate(out, index, style, depth + 1);
        write(out, item, style, depth + 1)?;
    }
    close(out, items.is_empty(), style, depth);
    out.push(']');
    Ok(())
}

fn separate(out: &mut String, index: usize, style: Style, depth: usize) {
    if index > 0 {
        out.push(',');
    }
    match style {
        Style::Spaced if index > 0 => out.push(' '),
        Style::Indented(width) => new_line(out, width * depth),
        _ => {}
    }
}

fn close(out: &mut String, empty: bool, style: Style, depth: usize) {
    if let Style::Indented(width) = style
        && !empty
    {
        new_line(out, width * depth);
    }
}

fn new_line(out: &mut String, spaces: usize) {
    out.push('\n');
    out.extend(std::iter::repeat_n(' ', spaces));
}

fn write_text(out: &mut String, text: &str) {
    out.push('"');
    let mut start = 0;
    for (index, byte) in text.bytes().enumerate() {
        let escape = match byte {
            b'"' => "\\\"",
            b'\\' => "\\\\",
            b'\n' => "\\n",
            b'\r' => "\\r",
            b'\t' => "\\t",
            0x08 => "\\b",
            0x0c => "\\f",
            0x00..0x20 => "",
            _ => continue,
        };
        out.push_str(&text[start..index]);
        if escape.is_empty() {
            out.push_str(&format!("\\u{byte:04x}"));
        } else {
            out.push_str(escape);
        }
        start = index + 1;
    }
    out.push_str(&text[start..]);
    out.push('"');
}

/// Decodes JSON text.
pub fn decode(text: &str) -> Result {
    let mut deserializer = serde_json::Deserializer::from_str(text);
    let value = Seed
        .deserialize(&mut deserializer)
        .and_then(|value| deserializer.end().map(|()| value));
    value.map_err(|error| value_error(format!("invalid JSON: {error}")))
}

struct Seed;

impl<'de> DeserializeSeed<'de> for Seed {
    type Value = Value;

    fn deserialize<D: Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> std::result::Result<Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Seed {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON value")
    }

    fn visit_bool<E>(self, value: bool) -> std::result::Result<Value, E> {
        Ok(Value::Bool(value))
    }

    fn visit_i64<E>(self, value: i64) -> std::result::Result<Value, E> {
        Ok(Value::Int(value))
    }

    fn visit_u64<E>(self, value: u64) -> std::result::Result<Value, E> {
        Ok(Value::big(value.into()))
    }

    fn visit_f64<E>(self, value: f64) -> std::result::Result<Value, E> {
        Ok(Value::Float(value))
    }

    fn visit_str<E>(self, value: &str) -> std::result::Result<Value, E> {
        Ok(Value::str(value))
    }

    fn visit_string<E>(self, value: String) -> std::result::Result<Value, E> {
        Ok(Value::str(value))
    }

    fn visit_unit<E>(self) -> std::result::Result<Value, E> {
        Ok(Value::None)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut access: A) -> std::result::Result<Value, A::Error> {
        let mut items = Vec::new();
        while let Some(item) = access.next_element_seed(Self)? {
            items.push(item);
        }
        Ok(Value::list(items))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut access: A) -> std::result::Result<Value, A::Error> {
        let mut items = Dict::default();
        while let Some(key) = access.next_key_seed(Self)? {
            let value = access.next_value_seed(Self)?;
            items
                .insert(key, value)
                .map_err(|_| A::Error::custom("invalid object key"))?;
        }
        Ok(Value::dict(items))
    }
}

/// Returns true for an object that JSON can represent, such as a data class.
pub fn is_object(value: &Value) -> bool {
    matches!(value, Value::Instance(instance) if instance.class.data().is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_order_and_types() {
        let text = r#"{"z": 1, "a": [1.5, true, null, "Привет\n"], "big": 18446744073709551615}"#;
        let value = decode(text).unwrap_or_default();
        assert_eq!(encode(&value, Style::Spaced).unwrap_or_default(), text);
        assert!(decode("{\"a\": 1} x").is_err());
        assert!(decode(&"[".repeat(100_000)).is_err());
    }
}
