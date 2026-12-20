//! The `%` operator on text, with the rules of `CPython`'s `printf`-style formatting.

use std::borrow::Cow;
use std::cell::RefCell;
use std::rc::Rc;

use num_bigint::{BigInt, Sign};

use crate::dict::Dict;
use crate::error::{Result, type_error, value_error};
use crate::format::ascii;
use crate::interp::Vm;
use crate::number::float_to_int;
use crate::value::Value;

/// Largest width or precision, so that a program cannot ask for gigabytes of spaces.
const MAX_SIZE: u64 = 1 << 20;

/// Directive conversions that are accepted.
const KINDS: &str = "diouxXeEfFgGcrsa";

/// What a `%(name)s` does when the mapping has no such key.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Missing {
    /// Raise `KeyError`, as Python does.
    Raise,
    /// Write `-` in place of the value, as `logging` does.
    Dash,
}

/// Formats `template` with `values`, the right side of `%`.
///
/// A tuple gives the positional values. Any other value, a dict included, is the only positional
/// value, and a dict also serves `%(name)s`.
pub fn format(vm: &mut Vm, template: &str, values: &Value, missing: Missing) -> Result<String> {
    let chars: Vec<char> = template.chars().collect();
    let mut arguments = Arguments::new(values);
    let mut out = String::with_capacity(template.len() + 16);
    let mut index = 0;
    while let Some(&ch) = chars.get(index) {
        index += 1;
        if ch != '%' {
            out.push(ch);
        } else if chars.get(index) == Some(&'%') {
            out.push('%');
            index += 1;
        } else {
            let directive = Directive::read(vm, &chars, &mut index, &mut arguments, missing)?;
            out.push_str(&directive.render(vm, &mut arguments)?);
        }
    }
    arguments.finish()?;
    Ok(out)
}

/// The values on the right side of `%`.
struct Arguments<'a> {
    /// Positional values that the next conversions take, in order.
    values: Cow<'a, [Value]>,
    next: usize,
    /// What `%(name)s` looks up, if the right side has one.
    mapping: Option<Mapping<'a>>,
}

/// A right side that serves `%(name)s`.
#[derive(Clone, Copy)]
enum Mapping<'a> {
    Dict(&'a Rc<RefCell<Dict>>),
    /// Python also takes a list or bytes as a mapping, which fails on a text key.
    Sequence(&'static str),
}

impl<'a> Arguments<'a> {
    fn new(values: &'a Value) -> Self {
        let single = Cow::Borrowed(std::slice::from_ref(values));
        let (values, mapping) = match values {
            Value::Tuple(items) => (Cow::Borrowed(items.as_slice()), None),
            Value::Dict(dict) => (single, Some(Mapping::Dict(dict))),
            Value::List(_) => (single, Some(Mapping::Sequence("list"))),
            Value::Bytes(_) => (single, Some(Mapping::Sequence("byte"))),
            _ => (single, None),
        };
        Self {
            values,
            next: 0,
            mapping,
        }
    }

    fn next_value(&mut self) -> Result<Value> {
        let value = self
            .values
            .get(self.next)
            .ok_or_else(|| type_error("not enough arguments for format string"))?;
        self.next += 1;
        Ok(value.clone())
    }

    /// Looks up `%(name)s`.
    fn lookup(&self, name: &str) -> Result<Option<Value>> {
        match self.mapping {
            Some(Mapping::Dict(dict)) => Ok(dict.borrow().get_str(name).cloned()),
            Some(Mapping::Sequence(kind)) => Err(type_error(format!(
                "{kind} indices must be integers or slices, not str"
            ))),
            None => Ok(None),
        }
    }

    /// Makes a looked-up value the only one left, as `CPython` does: the next conversion takes
    /// it, and no positional value can follow it.
    fn replace_with(&mut self, value: Value) {
        self.values = Cow::Owned(vec![value]);
        self.next = 0;
    }

    /// A tuple or a single value must have all its values used, unless a mapping was given.
    fn finish(&self) -> Result<()> {
        if self.mapping.is_none() && self.next < self.values.len() {
            return Err(type_error(
                "not all arguments converted during string formatting",
            ));
        }
        Ok(())
    }
}

/// One directive, such as `%(name)-8.3f`.
struct Directive {
    /// The key was missing and `logging` writes a dash instead of the value.
    dash: bool,
    spec: Spec,
}

/// Flags, width, precision, and conversion of a directive.
#[derive(Default)]
struct Spec {
    /// The flag characters from `-+ #0`, and `-` after a negative `*` width.
    flags: String,
    width: usize,
    precision: Option<usize>,
    kind: char,
    kind_index: usize,
    /// A width or precision that is too big. `CPython` reports it after the value is taken.
    oversize: Option<&'static str>,
}

impl Directive {
    /// Reads the directive after its `%`. A key is looked up first, then the `*` values are
    /// taken, as in `CPython`.
    fn read(
        vm: &Vm,
        chars: &[char],
        index: &mut usize,
        arguments: &mut Arguments<'_>,
        missing: Missing,
    ) -> Result<Self> {
        let mut dash = false;
        if chars.get(*index) == Some(&'(') {
            if arguments.mapping.is_none() {
                return Err(type_error("format requires a mapping"));
            }
            *index += 1;
            let name = read_key(chars, index)?;
            match arguments.lookup(&name)? {
                Some(value) => arguments.replace_with(value),
                None if missing == Missing::Dash => dash = true,
                None => return Err(vm.key_error(&Value::str(name))),
            }
        }
        let mut spec = Spec::default();
        while let Some(&flag) = chars.get(*index).filter(|ch| "-+ #0".contains(**ch)) {
            spec.flags.push(flag);
            *index += 1;
        }
        if chars.get(*index) == Some(&'*') {
            *index += 1;
            let width = star(arguments, "ssize_t")?;
            if width < 0 {
                spec.flags.push('-');
            }
            spec.width = spec.fit(width.unsigned_abs(), "width too big");
        } else {
            spec.width = literal(chars, index, "width too big")?;
        }
        if chars.get(*index) == Some(&'.') {
            *index += 1;
            spec.precision = Some(if chars.get(*index) == Some(&'*') {
                *index += 1;
                // A negative precision means none is given, which `CPython` takes as zero.
                let precision = star(arguments, "int")?;
                if i32::try_from(precision).is_err() {
                    return Err(overflow("int"));
                }
                spec.fit(precision.max(0).unsigned_abs(), "precision too big")
            } else {
                literal(chars, index, "precision too big")?
            });
        }
        // One length modifier is accepted and ignored, as in Python.
        if matches!(chars.get(*index), Some('h' | 'l' | 'L')) {
            *index += 1;
        }
        let Some(&kind) = chars.get(*index) else {
            return Err(value_error("incomplete format"));
        };
        spec.kind = kind;
        spec.kind_index = *index;
        *index += 1;
        Ok(Self { dash, spec })
    }

    /// Takes the value, then formats it.
    fn render(self, vm: &mut Vm, arguments: &mut Arguments<'_>) -> Result<String> {
        if self.dash {
            return Ok("-".to_string());
        }
        let value = arguments.next_value()?;
        if !KINDS.contains(self.spec.kind) {
            return Err(value_error(format!(
                "unsupported format character '{}' (0x{:x}) at index {}",
                self.spec.kind,
                u32::from(self.spec.kind),
                self.spec.kind_index
            )));
        }
        if let Some(message) = self.spec.oversize {
            return Err(value_error(message));
        }
        self.spec.convert(vm, &value)
    }
}

/// Reads `name` in `%(name)s`, where parentheses may nest.
fn read_key(chars: &[char], index: &mut usize) -> Result<String> {
    let start = *index;
    let mut depth = 1;
    while let Some(&ch) = chars.get(*index) {
        *index += 1;
        match ch {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Ok(chars[start..*index - 1].iter().collect());
                }
            }
            _ => {}
        }
    }
    Err(value_error("incomplete format key"))
}

/// Reads a width or precision written in the format. `CPython` rejects one that is too big
/// before it takes any value.
fn literal(chars: &[char], index: &mut usize, too_big: &'static str) -> Result<usize> {
    let number = read_number(chars, index).unwrap_or(0);
    if number > MAX_SIZE {
        return Err(value_error(too_big));
    }
    Ok(usize::try_from(number).unwrap_or_default())
}

/// Reads a decimal number, or returns `None` when there are no digits. The number saturates.
fn read_number(chars: &[char], index: &mut usize) -> Option<u64> {
    let mut number = None;
    while let Some(digit) = chars.get(*index).and_then(|ch| ch.to_digit(10)) {
        let value = number
            .unwrap_or(0_u64)
            .saturating_mul(10)
            .saturating_add(u64::from(digit));
        number = Some(value);
        *index += 1;
    }
    number
}

/// Takes a `*` value, which must be an integer that fits the C type `c_type`.
fn star(arguments: &mut Arguments<'_>, c_type: &str) -> Result<i64> {
    match arguments.next_value()? {
        Value::Int(number) => Ok(number),
        Value::Bool(flag) => Ok(i64::from(flag)),
        Value::Big(_) => Err(overflow(c_type)),
        _ => Err(type_error("* wants int")),
    }
}

fn overflow(c_type: &str) -> Box<crate::error::Raise> {
    crate::error::raise(
        "OverflowError",
        format!("Python int too large to convert to C {c_type}"),
    )
}

impl Spec {
    /// Keeps a width or precision that can be built, and records one that is too big.
    fn fit(&mut self, number: u64, too_big: &'static str) -> usize {
        if number > MAX_SIZE {
            self.oversize.get_or_insert(too_big);
            return 0;
        }
        usize::try_from(number).unwrap_or_default()
    }

    fn convert(&self, vm: &mut Vm, value: &Value) -> Result<String> {
        match self.kind {
            's' => {
                let text = vm.str(value)?;
                Ok(self.text(&text))
            }
            'r' => {
                let text = vm.repr(value)?;
                Ok(self.text(&text))
            }
            'a' => {
                let text = ascii(&vm.repr(value)?);
                Ok(self.text(&text))
            }
            'c' => Ok(self.pad("", &character(value)?, false)),
            'd' | 'i' | 'u' => self.integer(value, 10),
            'x' | 'X' => self.integer(value, 16),
            'o' => self.integer(value, 8),
            _ => self.float(value),
        }
    }

    /// Text, cut to the precision.
    fn text(&self, text: &str) -> String {
        match self.precision {
            Some(precision) => {
                let cut: String = text.chars().take(precision).collect();
                self.pad("", &cut, false)
            }
            None => self.pad("", text, false),
        }
    }

    fn integer(&self, value: &Value, radix: u32) -> Result<String> {
        let number = self.integer_value(value)?;
        let mut digits = number.magnitude().to_str_radix(radix);
        if self.kind == 'X' {
            digits.make_ascii_uppercase();
        }
        if let Some(precision) = self.precision
            && digits.len() < precision
        {
            digits.insert_str(0, &"0".repeat(precision - digits.len()));
        }
        let mut prefix = String::from(self.sign(number.sign() == Sign::Minus));
        if self.has('#') {
            prefix.push_str(match self.kind {
                'x' => "0x",
                'X' => "0X",
                'o' => "0o",
                _ => "",
            });
        }
        Ok(self.pad(&prefix, &digits, true))
    }

    fn integer_value(&self, value: &Value) -> Result<BigInt> {
        let decimal = matches!(self.kind, 'd' | 'i' | 'u');
        let value = match value {
            // Floats are cut to integers for the decimal conversions only.
            Value::Float(number) if decimal => float_to_int(*number)?,
            other => other.clone(),
        };
        match value {
            Value::Int(number) => Ok(BigInt::from(number)),
            Value::Bool(flag) => Ok(BigInt::from(u8::from(flag))),
            Value::Big(number) => Ok((*number).clone()),
            other => Err(type_error(format!(
                "%{} format: {} is required, not {}",
                self.kind,
                if decimal {
                    "a real number"
                } else {
                    "an integer"
                },
                type_name(&other)
            ))),
        }
    }

    fn float(&self, value: &Value) -> Result<String> {
        let Some(number) = value.number() else {
            return Err(type_error(format!(
                "must be real number, not {}",
                type_name(value)
            )));
        };
        let number = number.to_f64()?;
        let negative = number.is_sign_negative() && !number.is_nan();
        let body = self.float_body(number.abs());
        let sign = self.sign(negative);
        Ok(self.pad(sign, &body, true))
    }

    /// The digits of a float without its sign.
    fn float_body(&self, magnitude: f64) -> String {
        let precision = self.precision.unwrap_or(6);
        let text = if magnitude.is_nan() {
            "nan".to_string()
        } else if magnitude.is_infinite() {
            "inf".to_string()
        } else {
            match self.kind.to_ascii_lowercase() {
                'f' => {
                    insert_point_if(self.has('#') && precision == 0, fixed(magnitude, precision))
                }
                'e' => insert_point_if(
                    self.has('#') && precision == 0,
                    exponent_form(magnitude, precision),
                ),
                _ => general(magnitude, precision.max(1), self.has('#')),
            }
        };
        if self.kind.is_ascii_uppercase() {
            text.to_uppercase()
        } else {
            text
        }
    }

    fn has(&self, flag: char) -> bool {
        self.flags.contains(flag)
    }

    fn sign(&self, negative: bool) -> &'static str {
        if negative {
            "-"
        } else if self.has('+') {
            "+"
        } else if self.has(' ') {
            " "
        } else {
            ""
        }
    }

    /// Adds padding to the width. Zeros go after the sign when `zero` allows it.
    fn pad(&self, prefix: &str, body: &str, zero: bool) -> String {
        let length = prefix.chars().count() + body.chars().count();
        let fill = self.width.saturating_sub(length);
        if self.has('-') {
            format!("{prefix}{body}{}", " ".repeat(fill))
        } else if zero && self.has('0') {
            format!("{prefix}{}{body}", "0".repeat(fill))
        } else {
            format!("{}{prefix}{body}", " ".repeat(fill))
        }
    }
}

/// Fixed-point digits with `decimals` places.
fn fixed(magnitude: f64, decimals: usize) -> String {
    format!("{magnitude:.decimals$}")
}

/// Digits such as `1.500000e+00`.
fn exponent_form(magnitude: f64, decimals: usize) -> String {
    let text = format!("{magnitude:.decimals$e}");
    let (mantissa, exponent) = text.split_once('e').unwrap_or((&text, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let sign = if exponent < 0 { '-' } else { '+' };
    format!("{mantissa}e{sign}{:02}", exponent.unsigned_abs())
}

/// The `%g` rule: fixed-point or exponent form by the exponent, without trailing zeros.
fn general(magnitude: f64, precision: usize, alternate: bool) -> String {
    let decimals = precision - 1;
    let rounded = format!("{magnitude:.decimals$e}");
    let exponent: i64 = rounded
        .split_once('e')
        .and_then(|(_, exponent)| exponent.parse().ok())
        .unwrap_or(0);
    let precision_i64 = i64::try_from(precision).unwrap_or(i64::MAX);
    let text = if (-4..precision_i64).contains(&exponent) {
        let fraction = precision_i64 - 1 - exponent;
        fixed(magnitude, usize::try_from(fraction).unwrap_or(0))
    } else {
        exponent_form(magnitude, decimals)
    };
    if alternate {
        insert_point_if(true, text)
    } else {
        trim_zeros(&text)
    }
}

/// Adds a decimal point to the mantissa when it has none and `condition` holds.
fn insert_point_if(condition: bool, text: String) -> String {
    if !condition || text.contains('.') {
        return text;
    }
    let at = text.find('e').unwrap_or(text.len());
    let (mantissa, exponent) = text.split_at(at);
    format!("{mantissa}.{exponent}")
}

/// Removes trailing zeros of the fraction, and the point when nothing follows it.
fn trim_zeros(text: &str) -> String {
    let at = text.find('e').unwrap_or(text.len());
    let (mantissa, exponent) = text.split_at(at);
    let mantissa = if mantissa.contains('.') {
        mantissa.trim_end_matches('0').trim_end_matches('.')
    } else {
        mantissa
    };
    format!("{mantissa}{exponent}")
}

/// The text of `%c`: a character, or the character with an integer code.
fn character(value: &Value) -> Result<String> {
    let code = match value {
        Value::Str(text) if text.chars().count() == 1 => return Ok(text.to_string()),
        Value::Int(number) => *number,
        Value::Bool(flag) => i64::from(*flag),
        Value::Big(_) => return Err(out_of_range()),
        _ => return Err(type_error("%c requires int or char")),
    };
    u32::try_from(code)
        .ok()
        .and_then(char::from_u32)
        .map(|ch| ch.to_string())
        .ok_or_else(out_of_range)
}

fn out_of_range() -> Box<crate::error::Raise> {
    crate::error::raise("OverflowError", "%c arg not in range(0x110000)")
}

/// The type name that Python shows in messages.
fn type_name(value: &Value) -> String {
    match value {
        Value::None => "NoneType".to_string(),
        other => other.type_name(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trims_and_points() {
        assert_eq!(trim_zeros("1.500000"), "1.5");
        assert_eq!(trim_zeros("100.000"), "100");
        assert_eq!(trim_zeros("1.000000e+20"), "1e+20");
        assert_eq!(insert_point_if(true, "1".to_string()), "1.");
        assert_eq!(insert_point_if(true, "1e+00".to_string()), "1.e+00");
    }

    #[test]
    fn general_matches_c() {
        assert_eq!(general(0.0, 6, false), "0");
        assert_eq!(general(1e-5, 6, false), "1e-05");
        assert_eq!(general(123_456_789.0, 6, false), "1.23457e+08");
        assert_eq!(general(1.5, 6, true), "1.50000");
        assert_eq!(general(100.0, 3, true), "100.");
    }
}
