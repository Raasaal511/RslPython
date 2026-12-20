//! `str.format` and `str.format_map`: replacement fields such as `{0.name}`, `{key[1]}`, `{!r}`
//! and `{:{width}}`.

use crate::error::{Result, type_error, value_error};
use crate::format::ascii;
use crate::interp::Vm;
use crate::value::{Sym, Value};

/// Depth of replacement fields that a format spec may hold, as in `CPython`.
const MAX_DEPTH: usize = 2;

/// How the fields of a call find their values.
struct Call<'a> {
    /// Positional arguments.
    positional: &'a [Value],
    /// Mapping of the keyword arguments.
    keywords: &'a Value,
    /// Next field of automatic numbering.
    next: usize,
    /// Whether the fields so far were numbered by position or automatically.
    numbering: Option<bool>,
}

/// Implements `str.format`. The arguments are the keyword dict, the receiver and the positional
/// arguments.
pub fn format(vm: &mut Vm, args: &[Value]) -> Result {
    let template = template_text(&args[1])?;
    let mut call = Call {
        positional: &args[2..],
        keywords: &args[0],
        next: 0,
        numbering: None,
    };
    render(vm, &template, &mut call, MAX_DEPTH).map(Value::str)
}

/// Implements `str.format_map`, which looks the names up in a mapping.
pub fn format_map(vm: &mut Vm, receiver: &Value, mapping: &Value) -> Result {
    let template = template_text(receiver)?;
    let mut call = Call {
        positional: &[],
        keywords: mapping,
        next: 0,
        numbering: None,
    };
    render(vm, &template, &mut call, MAX_DEPTH).map(Value::str)
}

fn template_text(value: &Value) -> Result<String> {
    match value {
        Value::Str(text) => Ok(text.to_string()),
        other => Err(type_error(format!(
            "method expects `str`, found `{}`",
            other.type_name()
        ))),
    }
}

/// Writes the text of a template, with its fields replaced.
fn render(vm: &mut Vm, template: &str, call: &mut Call<'_>, depth: usize) -> Result<String> {
    if depth == 0 {
        return Err(value_error("Max string recursion exceeded"));
    }
    let chars: Vec<char> = template.chars().collect();
    let mut out = String::with_capacity(template.len());
    let mut index = 0;
    while index < chars.len() {
        let next = chars.get(index + 1).copied();
        match chars[index] {
            '{' if next == Some('{') => {
                out.push('{');
                index += 2;
            }
            '}' if next == Some('}') => {
                out.push('}');
                index += 2;
            }
            '}' => return Err(value_error("Single '}' encountered in format string")),
            '{' => {
                let end = field_end(&chars, index + 1)?;
                let field: String = chars[index + 1..end].iter().collect();
                out.push_str(&replacement(vm, &field, call, depth)?);
                index = end + 1;
            }
            ch => {
                out.push(ch);
                index += 1;
            }
        }
    }
    Ok(out)
}

/// Finds the `}` that closes the field which starts at `start`, skipping nested fields.
fn field_end(chars: &[char], start: usize) -> Result<usize> {
    if start == chars.len() {
        return Err(value_error("Single '{' encountered in format string"));
    }
    let mut depth = 1;
    let mut offset = 0;
    while let Some(ch) = chars.get(start + offset) {
        match ch {
            // Brackets hide braces, as in `{0[}]`.
            '[' => match chars[start + offset..].iter().position(|ch| *ch == ']') {
                Some(close) => offset += close,
                None => break,
            },
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Ok(start + offset);
                }
            }
            _ => {}
        }
        offset += 1;
    }
    Err(value_error("expected '}' before end of string"))
}

/// Writes one replacement field, given the text between its braces.
fn replacement(vm: &mut Vm, field: &str, call: &mut Call<'_>, depth: usize) -> Result<String> {
    let name_end = name_end(field);
    let (name, rest) = field.split_at(name_end);
    let (conversion, spec) = split_conversion(rest)?;
    let value = resolve(vm, name, call)?;
    let spec = if spec.contains('{') {
        render(vm, spec, call, depth - 1)?
    } else {
        spec.to_string()
    };
    match conversion {
        None | Some('s') => vm.format(&value, false, &spec),
        Some('r') => vm.format(&value, true, &spec),
        Some('a') => {
            let text = ascii(&vm.repr(&value)?);
            crate::format::format_value(&Value::None, &text, &spec)
        }
        Some(other) => Err(value_error(format!("Unknown conversion specifier {other}"))),
    }
}

/// Finds where a field name ends: at the first `:` or `!` that is not inside brackets.
fn name_end(field: &str) -> usize {
    let mut in_brackets = false;
    for (offset, ch) in field.char_indices() {
        match ch {
            '[' => in_brackets = true,
            ']' => in_brackets = false,
            ':' | '!' if !in_brackets => return offset,
            _ => {}
        }
    }
    field.len()
}

/// Splits the text after a field name into its conversion and its format spec.
fn split_conversion(rest: &str) -> Result<(Option<char>, &str)> {
    match rest.strip_prefix('!') {
        Some(after) => {
            let mut chars = after.chars();
            let Some(conversion) = chars.next() else {
                return Err(value_error("unmatched '{' in format spec"));
            };
            let tail = chars.as_str();
            if tail.is_empty() {
                return Ok((Some(conversion), ""));
            }
            match tail.strip_prefix(':') {
                Some(spec) => Ok((Some(conversion), spec)),
                None => Err(value_error("expected ':' after conversion specifier")),
            }
        }
        None => Ok((None, rest.strip_prefix(':').unwrap_or(rest))),
    }
}

/// Finds the value of a field name such as `0.real` or `key[1]`.
fn resolve(vm: &mut Vm, name: &str, call: &mut Call<'_>) -> Result<Value> {
    let arg_end = name.find(['.', '[']).unwrap_or(name.len());
    let (arg, mut accessors) = name.split_at(arg_end);
    let mut value = if arg.is_empty() {
        let index = automatic(call)?;
        positional(call, index)?
    } else if arg.bytes().all(|byte| byte.is_ascii_digit()) {
        if call.numbering == Some(true) {
            return Err(value_error(
                "cannot switch from automatic field numbering to manual field specification",
            ));
        }
        call.numbering = Some(false);
        positional(call, arg.parse().unwrap_or(usize::MAX))?
    } else {
        vm.index(call.keywords, &Value::str(arg))?
    };
    while !accessors.is_empty() {
        if let Some(rest) = accessors.strip_prefix('.') {
            let end = rest.find(['.', '[']).unwrap_or(rest.len());
            let attribute = &rest[..end];
            if attribute.is_empty() {
                return Err(value_error("Empty attribute in format string"));
            }
            value = vm.get_attr(&value, Sym::new(attribute))?;
            accessors = &rest[end..];
        } else if let Some(rest) = accessors.strip_prefix('[') {
            let Some(close) = rest.find(']') else {
                return Err(value_error("Missing ']' in format string"));
            };
            let key = &rest[..close];
            if key.is_empty() {
                return Err(value_error("Empty attribute in format string"));
            }
            let key = if key.bytes().all(|byte| byte.is_ascii_digit()) {
                Value::Int(key.parse().unwrap_or(i64::MAX))
            } else {
                Value::str(key)
            };
            value = vm.index(&value, &key)?;
            accessors = &rest[close + 1..];
            if !accessors.is_empty() && !accessors.starts_with(['.', '[']) {
                return Err(value_error(
                    "Only '.' or '[' may follow ']' in format field specifier",
                ));
            }
        } else {
            return Err(value_error(
                "Only '.' or '[' may follow ']' in format field specifier",
            ));
        }
    }
    Ok(value)
}

/// Takes the next position of automatic numbering.
fn automatic(call: &mut Call<'_>) -> Result<usize> {
    if call.numbering == Some(false) {
        return Err(value_error(
            "cannot switch from manual field specification to automatic field numbering",
        ));
    }
    call.numbering = Some(true);
    let index = call.next;
    call.next += 1;
    Ok(index)
}

fn positional(call: &Call<'_>, index: usize) -> Result<Value> {
    call.positional.get(index).cloned().ok_or_else(|| {
        crate::error::raise(
            "IndexError",
            format!("Replacement index {index} out of range for positional args tuple"),
        )
    })
}
