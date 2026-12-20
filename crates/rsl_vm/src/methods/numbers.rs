//! Methods of `int` and `float`.

use num_bigint::{BigInt, BigUint, Sign};
use num_traits::{One, Signed, Zero};

use super::{unicode, wrong_receiver};
use crate::builtins::{given, integer, natives, option, text};
use crate::error::{Result, value_error};
use crate::value::{Native, Value};

/// Largest `length` of `int.to_bytes`, to keep the allocation small.
const MAX_LENGTH: usize = 1 << 24;

/// Methods of `int`.
pub static INT: &[Native] = natives! {
    "as_integer_ratio"("self") 1 |_, args| Ok(Value::tuple(vec![args[0].clone(), Value::Int(1)]));
    "bit_count"("self") 1 |_, args| {
        let count = match &args[0] {
            Value::Int(number) => number.unsigned_abs().count_ones() as usize,
            Value::Big(number) => number
                .magnitude()
                .iter_u64_digits()
                .map(|digit| digit.count_ones() as usize)
                .sum(),
            other => return Err(wrong_receiver("int", other)),
        };
        Ok(Value::len(count))
    };
    "bit_length"("self") 1 |_, args| {
        let length = match &args[0] {
            Value::Int(number) => 64 - number.unsigned_abs().leading_zeros() as usize,
            Value::Big(number) => usize::try_from(number.bits()).unwrap_or(usize::MAX),
            other => return Err(wrong_receiver("int", other)),
        };
        Ok(Value::len(length))
    };
    "conjugate"("self") 1 |_, args| Ok(args[0].clone());
    "is_integer"("self") 1 |_, _| Ok(Value::Bool(true));
    "to_bytes"("self", "length", "byteorder", "signed") 1 |vm, args| {
        let number = this_int(args)?;
        let length = match option(args, 1) {
            Some(length) => integer(length, "to_bytes()")?,
            None => 1,
        };
        let length = usize::try_from(length)
            .map_err(|_| value_error("length argument must be non-negative"))?;
        let little = byte_order(args, 2)?;
        let signed = match given(args, 3) {
            Some(signed) => vm.truthy(signed)?,
            None => false,
        };
        let mut digits = encode(&number, length, signed)?;
        if little {
            digits.reverse();
        }
        Ok(crate::bytes::value(digits))
    };
};

/// Static methods of `int`.
pub static INT_STATIC: &[Native] = natives! {
    "from_bytes"("bytes", "byteorder", "signed") 1 |vm, args| {
        let source = match &args[0] {
            Value::Bytes(bytes) => bytes.to_vec(),
            other => {
                let mut digits = Vec::new();
                for item in vm.collect(other)? {
                    let byte = integer(&item, "from_bytes()")?;
                    digits.push(
                        u8::try_from(byte)
                            .map_err(|_| value_error("bytes must be in range(0, 256)"))?,
                    );
                }
                digits
            }
        };
        let little = byte_order(args, 1)?;
        let signed = match given(args, 2) {
            Some(signed) => vm.truthy(signed)?,
            None => false,
        };
        let mut digits = source;
        if little {
            digits.reverse();
        }
        let mut number = BigInt::from_bytes_be(Sign::Plus, &digits);
        if signed && digits.first().is_some_and(|byte| byte & 0x80 != 0) {
            number -= BigInt::one() << (8 * digits.len());
        }
        Ok(Value::big(number))
    };
};

/// Methods of `float`.
pub static FLOAT: &[Native] = natives! {
    "as_integer_ratio"("self") 1 |_, args| {
        let value = this_float(args)?;
        if value.is_nan() {
            return Err(value_error("cannot convert NaN to integer ratio"));
        }
        if value.is_infinite() {
            return Err(crate::error::raise(
                "OverflowError",
                "cannot convert Infinity to integer ratio",
            ));
        }
        let (numerator, denominator) = ratio(value);
        Ok(Value::tuple(vec![Value::big(numerator), Value::big(denominator)]))
    };
    "conjugate"("self") 1 |_, args| Ok(Value::Float(this_float(args)?));
    "hex"("self") 1 |_, args| Ok(Value::str(hex(this_float(args)?)));
    "is_integer"("self") 1 |_, args| {
        let value = this_float(args)?;
        Ok(Value::Bool(value.is_finite() && value.trunc() == value))
    };
};

/// Static methods of `float`.
pub static FLOAT_STATIC: &[Native] = natives! {
    "fromhex"("string") 1 |_, args| {
        let source = text(&args[0], "fromhex()")?;
        parse_hex(source.trim_matches(unicode::is_space))?
            .map(Value::Float)
            .ok_or_else(|| value_error("invalid hexadecimal floating-point string"))
    };
};

fn this_int(args: &[Value]) -> Result<BigInt> {
    match &args[0] {
        Value::Int(number) => Ok(BigInt::from(*number)),
        Value::Big(number) => Ok(number.as_ref().clone()),
        other => Err(wrong_receiver("int", other)),
    }
}

fn this_float(args: &[Value]) -> Result<f64> {
    match &args[0] {
        Value::Float(number) => Ok(*number),
        other => Err(wrong_receiver("float", other)),
    }
}

/// Reads the `byteorder` argument: true for little endian.
fn byte_order(args: &[Value], index: usize) -> Result<bool> {
    let Some(order) = option(args, index) else {
        return Ok(false);
    };
    match &**text(order, "byteorder")? {
        "big" => Ok(false),
        "little" => Ok(true),
        _ => Err(value_error("byteorder must be either 'little' or 'big'")),
    }
}

/// Writes an integer in big endian order with `length` bytes, as `int.to_bytes` does.
fn encode(number: &BigInt, length: usize, signed: bool) -> Result<Vec<u8>> {
    if length > MAX_LENGTH {
        return Err(crate::error::raise(
            "OverflowError",
            "int too big to convert",
        ));
    }
    if !signed && number.is_negative() {
        return Err(crate::error::raise(
            "OverflowError",
            "can't convert negative int to unsigned",
        ));
    }
    let fits = if signed {
        if length == 0 {
            number.is_zero()
        } else {
            let limit = BigInt::one() << (8 * length - 1);
            -&limit <= *number && *number < limit
        }
    } else {
        number.bits() <= 8 * length as u64
    };
    if !fits {
        return Err(crate::error::raise(
            "OverflowError",
            "int too big to convert",
        ));
    }
    let (fill, digits) = if number.is_zero() {
        (0, Vec::new())
    } else if signed {
        (
            if number.is_negative() { 0xff } else { 0 },
            number.to_signed_bytes_be(),
        )
    } else {
        (0, number.magnitude().to_bytes_be())
    };
    let mut out = vec![fill; length.saturating_sub(digits.len())];
    out.extend_from_slice(&digits);
    Ok(out)
}

/// Returns the numerator and denominator of a finite float, reduced as Python does.
fn ratio(value: f64) -> (BigInt, BigInt) {
    if value == 0.0 {
        return (BigInt::zero(), BigInt::one());
    }
    let bits = value.to_bits();
    let biased = (bits >> 52) & 0x7ff;
    let fraction = bits & ((1 << 52) - 1);
    let (mut mantissa, mut exponent) = if biased == 0 {
        (fraction, -1074)
    } else {
        (fraction | 1 << 52, biased as i64 - 1075)
    };
    if exponent < 0 {
        let shift = i64::from(mantissa.trailing_zeros()).min(-exponent);
        mantissa >>= shift;
        exponent += shift;
    }
    let (numerator, denominator) = if exponent >= 0 {
        (BigInt::from(mantissa) << exponent as usize, BigInt::one())
    } else {
        (
            BigInt::from(mantissa),
            BigInt::one() << (-exponent) as usize,
        )
    };
    if value < 0.0 {
        (-numerator, denominator)
    } else {
        (numerator, denominator)
    }
}

/// Writes a float as `float.hex` does, for example `0x1.8000000000000p+1`.
fn hex(value: f64) -> String {
    if value.is_nan() {
        return "nan".to_string();
    }
    let sign = if value.is_sign_negative() { "-" } else { "" };
    if value.is_infinite() {
        return format!("{sign}inf");
    }
    let bits = value.to_bits();
    let biased = (bits >> 52) & 0x7ff;
    let fraction = bits & ((1 << 52) - 1);
    if biased == 0 && fraction == 0 {
        return format!("{sign}0x0.0p+0");
    }
    let (lead, exponent) = if biased == 0 {
        (0, -1022)
    } else {
        (1, biased as i64 - 1023)
    };
    format!("{sign}0x{lead}.{fraction:013x}p{exponent:+}")
}

/// Reads a number written in hexadecimal, such as `0x1.8p1`, as `float.fromhex` does.
/// Returns `None` for text that is not such a number.
fn parse_hex(source: &str) -> Result<Option<f64>> {
    let (sign, body) = match source.strip_prefix('-') {
        Some(rest) => (-1.0, rest),
        None => (1.0, source.strip_prefix('+').unwrap_or(source)),
    };
    let lowered = body.to_ascii_lowercase();
    match lowered.as_str() {
        "inf" | "infinity" => return Ok(Some(sign * f64::INFINITY)),
        "nan" => return Ok(Some(f64::NAN)),
        _ => {}
    }
    let digits = lowered.strip_prefix("0x").unwrap_or(&lowered);
    let (mantissa_text, exponent_text) = match digits.split_once('p') {
        Some((mantissa, exponent)) => (mantissa, Some(exponent)),
        None => (digits, None),
    };
    let (whole, fraction) = mantissa_text.split_once('.').unwrap_or((mantissa_text, ""));
    if whole.is_empty() && fraction.is_empty() {
        return Ok(None);
    }
    let mut mantissa = BigUint::ZERO;
    for ch in whole.chars().chain(fraction.chars()) {
        let Some(digit) = ch.to_digit(16) else {
            return Ok(None);
        };
        mantissa = mantissa * 16_u32 + digit;
    }
    // Every digit after the point divides by 16.
    let mut exponent = -4 * i64::try_from(fraction.len()).unwrap_or(i64::MAX / 8);
    if let Some(text) = exponent_text {
        let (sign, digits) = match text.strip_prefix('-') {
            Some(rest) => (-1, rest),
            None => (1, text.strip_prefix('+').unwrap_or(text)),
        };
        if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
            return Ok(None);
        }
        // Huge exponents only matter as overflow or underflow, so they may be clipped.
        let value: i64 = digits.parse().unwrap_or(i64::MAX / 8);
        exponent = exponent.saturating_add(sign * value);
    }
    scale(&mantissa, exponent).map(|value| Some(sign * value))
}

/// Computes `mantissa * 2^exponent` with the rounding of a float.
fn scale(mantissa: &BigUint, exponent: i64) -> Result<f64> {
    if mantissa.is_zero() {
        return Ok(0.0);
    }
    let bits = mantissa.bits() as i64;
    let top = bits - 1 + exponent;
    if top > 1023 {
        return Err(crate::error::raise(
            "OverflowError",
            "hexadecimal value too large to represent as a float",
        ));
    }
    // Normal numbers keep 53 bits. Subnormal ones keep fewer, and the rest is rounded away.
    let keep = if top >= -1022 { 53 } else { 53 - (-1022 - top) };
    if keep < 0 {
        return Ok(0.0);
    }
    let shift = (bits - keep).max(0);
    let mut kept = u64::try_from(mantissa >> shift as usize).unwrap_or(0);
    if shift > 0 {
        let half = (mantissa >> (shift - 1) as usize) & BigUint::from(1_u8);
        let below = mantissa & ((BigUint::one() << (shift - 1) as usize) - BigUint::one());
        if half == BigUint::one() && (!below.is_zero() || kept % 2 == 1) {
            kept += 1;
        }
    }
    // Two factors keep every power of two in range, even the smallest subnormal one.
    let scale = exponent + shift;
    let half = scale / 2;
    Ok(kept as f64 * 2_f64.powi(half as i32) * 2_f64.powi((scale - half) as i32))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_is_written_like_python() {
        assert_eq!(hex(1.0), "0x1.0000000000000p+0");
        assert_eq!(hex(-0.0), "-0x0.0p+0");
        assert_eq!(hex(5e-324), "0x0.0000000000001p-1022");
    }

    #[test]
    fn ratios_are_reduced() {
        assert_eq!(ratio(-0.5), (BigInt::from(-1), BigInt::from(2)));
        assert_eq!(ratio(1.0), (BigInt::one(), BigInt::one()));
    }
}
