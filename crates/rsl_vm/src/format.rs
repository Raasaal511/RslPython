//! Number and string formatting that matches Python.

use std::borrow::Cow;
use std::fmt::Write as _;

use num_bigint::{BigInt, Sign};
use num_traits::ToPrimitive;

use crate::error::{Result, value_error};
use crate::methods::is_printable;
use crate::number::Number;
use crate::value::Value;

/// Shortest text that reads back as the same float.
pub fn float_repr(value: f64) -> String {
    if value.is_nan() {
        return "nan".to_string();
    }
    if value.is_infinite() {
        return if value > 0.0 { "inf" } else { "-inf" }.to_string();
    }
    let scientific = format!("{value:e}");
    let (digits, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    if (-4..16).contains(&exponent) {
        let text = value.to_string();
        return if text.contains('.') {
            text
        } else {
            text + ".0"
        };
    }
    format!("{digits}{}", exponent_text(exponent))
}

fn exponent_text(exponent: i32) -> String {
    let sign = if exponent < 0 { '-' } else { '+' };
    format!("e{sign}{:02}", exponent.abs())
}

/// Writes the code of a character as an escape sequence of a string literal.
fn push_escape(out: &mut String, ch: char) {
    // Writing to a string cannot fail.
    let _ = match u32::from(ch) {
        code @ ..0x100 => write!(out, "\\x{code:02x}"),
        code @ ..0x1_0000 => write!(out, "\\u{code:04x}"),
        code => write!(out, "\\U{code:08x}"),
    };
}

/// Escapes the non-ASCII characters of a repr, as the builtin `ascii` does.
pub fn ascii(repr: &str) -> String {
    let mut out = String::with_capacity(repr.len());
    for ch in repr.chars() {
        if ch.is_ascii() {
            out.push(ch);
        } else {
            push_escape(&mut out, ch);
        }
    }
    out
}

/// String literal with Python quoting.
pub fn str_repr(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(text.len() + 2);
    out.push(quote);
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if ch == quote => {
                out.push('\\');
                out.push(ch);
            }
            ch if is_printable(ch) => out.push(ch),
            ch => push_escape(&mut out, ch),
        }
    }
    out.push(quote);
    out
}

/// Parsed `[[fill]align][sign][#][0][width][,][.precision][type]`.
#[derive(Default)]
struct Spec {
    fill: Option<char>,
    align: Option<char>,
    sign: Option<char>,
    alternate: bool,
    width: usize,
    grouping: Option<char>,
    precision: Option<usize>,
    kind: Option<char>,
}

/// Widths above this are certainly mistakes.
const MAX_WIDTH: usize = 1 << 20;

fn parse_spec(text: &str) -> Result<Spec> {
    let chars: Vec<char> = text.chars().collect();
    let mut spec = Spec::default();
    let mut index = 0;
    let is_align = |ch: Option<&char>| matches!(ch, Some('<' | '>' | '^' | '='));
    if is_align(chars.get(1)) {
        spec.fill = Some(chars[0]);
        spec.align = Some(chars[1]);
        index = 2;
    } else if is_align(chars.first()) {
        spec.align = Some(chars[0]);
        index = 1;
    }
    if let Some(sign @ ('+' | '-' | ' ')) = chars.get(index) {
        spec.sign = Some(*sign);
        index += 1;
    }
    if chars.get(index) == Some(&'#') {
        spec.alternate = true;
        index += 1;
    }
    if chars.get(index) == Some(&'0') {
        spec.fill = spec.fill.or(Some('0'));
        spec.align = spec.align.or(Some('='));
        index += 1;
    }
    let number = |index: &mut usize| {
        let mut value = None;
        while let Some(digit) = chars.get(*index).and_then(|ch| ch.to_digit(10)) {
            value = Some((value.unwrap_or(0_usize) * 10 + digit as usize).min(MAX_WIDTH + 1));
            *index += 1;
        }
        value
    };
    spec.width = number(&mut index).unwrap_or(0);
    if let Some(separator @ (',' | '_')) = chars.get(index) {
        spec.grouping = Some(*separator);
        index += 1;
    }
    if chars.get(index) == Some(&'.') {
        index += 1;
        spec.precision = number(&mut index);
        if spec.precision.is_none() {
            return Err(value_error("format specifier is missing a precision"));
        }
    }
    if let Some(kind) = chars.get(index) {
        spec.kind = Some(*kind);
        index += 1;
    }
    if index != chars.len() || spec.width > MAX_WIDTH || spec.precision > Some(MAX_WIDTH) {
        return Err(value_error(format!("invalid format specifier `{text}`")));
    }
    Ok(spec)
}

/// Formats a builtin value. `text` is its plain string form.
pub fn format_value(value: &Value, text: &str, spec_text: &str) -> Result<String> {
    if spec_text.is_empty() {
        return Ok(text.to_string());
    }
    let spec = parse_spec(spec_text)?;
    let Some(number) = value.number() else {
        if !matches!(spec.kind, None | Some('s')) || spec.align == Some('=') {
            return Err(value_error(format!(
                "format specifier `{spec_text}` does not fit `{}`",
                value.type_name()
            )));
        }
        let cut: Cow<'_, str> = spec.precision.map_or(Cow::Borrowed(text), |precision| {
            Cow::Owned(text.chars().take(precision).collect())
        });
        return Ok(pad("", &cut, &spec, '<'));
    };
    let (negative, body) = number_body(&number, &spec, spec_text)?;
    let sign = match (negative, spec.sign) {
        (true, _) => "-",
        (false, Some('+')) => "+",
        (false, Some(' ')) => " ",
        _ => "",
    };
    Ok(pad(sign, &body, &spec, '>'))
}

fn number_body(number: &Number<'_>, spec: &Spec, spec_text: &str) -> Result<(bool, String)> {
    let wrong = || {
        value_error(format!(
            "invalid format specifier `{spec_text}` for a number"
        ))
    };
    let kind = spec.kind;
    if let (Number::Int(_) | Number::Big(_), None | Some('d' | 'x' | 'X' | 'o' | 'b' | 'c')) =
        (number, kind)
    {
        if spec.precision.is_some() {
            return Err(wrong());
        }
        let big = match number {
            Number::Int(value) => BigInt::from(*value),
            Number::Big(value) => value.as_ref().clone(),
            Number::Float(_) => BigInt::default(),
        };
        let digits = big.magnitude();
        let (prefix, body, group) = match kind {
            Some('x') => ("0x", digits.to_str_radix(16), 4),
            Some('X') => ("0X", digits.to_str_radix(16).to_uppercase(), 4),
            Some('o') => ("0o", digits.to_str_radix(8), 4),
            Some('b') => ("0b", digits.to_str_radix(2), 4),
            Some('c') => {
                let ch = big.to_u32().and_then(char::from_u32).ok_or_else(wrong)?;
                return Ok((false, ch.to_string()));
            }
            _ => ("", digits.to_string(), 3),
        };
        let body = grouped(&body, spec.grouping, group);
        let prefix = if spec.alternate { prefix } else { "" };
        return Ok((big.sign() == Sign::Minus, format!("{prefix}{body}")));
    }
    let value = number.to_f64()?;
    let negative = value.is_sign_negative() && !value.is_nan();
    let value = value.abs();
    if !value.is_finite() {
        return Ok((negative, float_repr(value)));
    }
    let precision = spec.precision.unwrap_or(6);
    let text = match kind {
        Some('f' | 'F') => format!("{value:.precision$}"),
        Some('e' | 'E') => scientific(value, precision),
        Some('%') => format!("{:.precision$}%", value * 100.0),
        Some('g' | 'G') => general(value, precision.max(1), false),
        None => spec.precision.map_or_else(
            || float_repr(value),
            |precision| general(value, precision.max(1), true),
        ),
        _ => return Err(wrong()),
    };
    let text = if matches!(kind, Some('E' | 'G' | 'F')) {
        text.to_uppercase()
    } else {
        text
    };
    let split = text
        .find(|ch: char| !ch.is_ascii_digit())
        .unwrap_or(text.len());
    let (whole, rest) = text.split_at(split);
    Ok((
        negative,
        format!("{}{rest}", grouped(whole, spec.grouping, 3)),
    ))
}

fn scientific(value: f64, precision: usize) -> String {
    let text = format!("{value:.precision$e}");
    let (digits, exponent) = text.split_once('e').unwrap_or((&text, "0"));
    format!("{digits}{}", exponent_text(exponent.parse().unwrap_or(0)))
}

fn general(value: f64, precision: usize, keep_point: bool) -> String {
    if value == 0.0 {
        return if keep_point { "0.0" } else { "0" }.to_string();
    }
    let rounded = format!("{value:.*e}", precision - 1);
    let exponent: i32 = rounded
        .split_once('e')
        .and_then(|(_, exponent)| exponent.parse().ok())
        .unwrap_or(0);
    let limit = i32::try_from(precision).unwrap_or(i32::MAX) - i32::from(keep_point);
    if exponent < -4 || exponent >= limit {
        let text = scientific(value, precision - 1);
        let (digits, exponent) = text.split_once('e').unwrap_or((&text, "+00"));
        return format!("{}e{exponent}", trim_fraction(digits));
    }
    let decimals = usize::try_from(i32::try_from(precision).unwrap_or(i32::MAX) - 1 - exponent);
    let text = format!("{value:.*}", decimals.unwrap_or(0));
    let text = trim_fraction(&text);
    if keep_point && !text.contains('.') {
        format!("{text}.0")
    } else {
        text.to_string()
    }
}

fn trim_fraction(text: &str) -> &str {
    if text.contains('.') {
        text.trim_end_matches('0').trim_end_matches('.')
    } else {
        text
    }
}

fn grouped(digits: &str, separator: Option<char>, size: usize) -> String {
    let Some(separator) = separator else {
        return digits.to_string();
    };
    let mut out = String::new();
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(size) {
            out.push(separator);
        }
        out.push(ch);
    }
    out
}

fn pad(sign: &str, body: &str, spec: &Spec, default: char) -> String {
    let length = sign.len() + body.chars().count();
    let missing = spec.width.saturating_sub(length);
    let fill = |count: usize| spec.fill.unwrap_or(' ').to_string().repeat(count);
    match spec.align.unwrap_or(default) {
        '<' => format!("{sign}{body}{}", fill(missing)),
        '^' => format!(
            "{}{sign}{body}{}",
            fill(missing / 2),
            fill(missing - missing / 2)
        ),
        '=' => format!("{sign}{}{body}", fill(missing)),
        _ => format!("{}{sign}{body}", fill(missing)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floats_match_python_repr() {
        for (value, text) in [
            (1.0, "1.0"),
            (0.1, "0.1"),
            (1e16, "1e+16"),
            (1.5e-7, "1.5e-07"),
            (123_456_789.125, "123456789.125"),
            (-0.0, "-0.0"),
        ] {
            assert_eq!(float_repr(value), text);
        }
    }

    #[test]
    fn formats_match_python() {
        for (value, spec, text) in [
            (Value::Float(2.5), ".2f", "2.50"),
            (Value::Float(1234.5), ",.1f", "1,234.5"),
            (Value::Float(0.256), ".1%", "25.6%"),
            (Value::Int(-42), "06d", "-00042"),
            (Value::Int(255), "#x", "0xff"),
            (Value::Int(1_234_567), ",", "1,234,567"),
            (Value::Float(1e-10), "g", "1e-10"),
            (Value::Float(3.0), "g", "3"),
            (Value::Float(1234.567), ".3", "1.23e+03"),
        ] {
            assert_eq!(format_value(&value, "", spec).unwrap_or_default(), text);
        }
        assert_eq!(
            format_value(&Value::None, "ab", "*^6").unwrap_or_default(),
            "**ab**"
        );
    }
}
