//! Number arithmetic. Integers never overflow and never pass through floats.

use std::borrow::Cow;
use std::cmp::Ordering;

use num_bigint::{BigInt, Sign};
use num_integer::Integer;
use num_traits::{FromPrimitive, Pow, Signed, ToPrimitive, Zero};
use rsl_bytecode::BinaryOp;

use crate::error::{Result, raise, value_error};
use crate::value::Value;

/// Largest integer result in bits, so that a typo cannot exhaust memory.
const MAX_BITS: u64 = 1 << 26;

/// Number taken from a value. `bool` counts as an integer.
#[derive(Clone, Debug)]
pub enum Number<'a> {
    /// Integer that fits 64 bits.
    Int(i64),
    /// Larger integer.
    Big(Cow<'a, BigInt>),
    /// Float.
    Float(f64),
}

impl Value {
    /// Returns the number held by a value.
    pub fn number(&self) -> Option<Number<'_>> {
        match self {
            Self::Int(value) => Some(Number::Int(*value)),
            Self::Float(value) => Some(Number::Float(*value)),
            Self::Bool(value) => Some(Number::Int(i64::from(*value))),
            Self::Big(value) => Some(Number::Big(Cow::Borrowed(value))),
            _ => None,
        }
    }
}

impl<'a> Number<'a> {
    /// Converts to a float. Integers beyond the float range are an error.
    pub fn to_f64(&self) -> Result<f64> {
        match self {
            Self::Int(value) => Ok(*value as f64),
            Self::Big(value) => value
                .to_f64()
                .filter(|value| value.is_finite())
                .ok_or_else(|| raise("OverflowError", "int too large to convert to float")),
            Self::Float(value) => Ok(*value),
        }
    }

    fn to_big(&self) -> Cow<'a, BigInt> {
        match self {
            Self::Int(value) => Cow::Owned(BigInt::from(*value)),
            Self::Big(value) => value.clone(),
            Self::Float(value) => Cow::Owned(BigInt::from_f64(*value).unwrap_or_default()),
        }
    }

    /// Returns true when the conversion to a float is certainly exact.
    const fn fits_float(&self) -> bool {
        matches!(self, Self::Int(value) if value.unsigned_abs() <= 1 << 53)
    }

    const fn is_float(&self) -> bool {
        matches!(self, Self::Float(_))
    }

    /// Compares exactly, even between large integers and floats.
    pub fn compare(&self, other: &Self) -> Option<Ordering> {
        match (self, other) {
            (Self::Int(a), Self::Int(b)) => Some(a.cmp(b)),
            (Self::Float(a), Self::Float(b)) => a.partial_cmp(b),
            (Self::Float(a), _) => compare_float(*a, other),
            (_, Self::Float(b)) => compare_float(*b, self).map(Ordering::reverse),
            _ => Some(self.to_big().cmp(&other.to_big())),
        }
    }
}

fn compare_float(float: f64, integer: &Number<'_>) -> Option<Ordering> {
    if float.is_nan() {
        return None;
    }
    if float.is_infinite() {
        return float.partial_cmp(&0.0);
    }
    let whole = BigInt::from_f64(float.trunc())?;
    Some(
        whole
            .cmp(&integer.to_big())
            .then_with(|| float.fract().partial_cmp(&0.0).unwrap_or(Ordering::Equal)),
    )
}

/// Applies an arithmetic or bit operator. Returns `None` when numbers do not support it.
pub fn arithmetic(op: BinaryOp, left: &Number<'_>, right: &Number<'_>) -> Result<Option<Value>> {
    if left.is_float() || right.is_float() || op == BinaryOp::Div {
        return float_arithmetic(op, left, right);
    }
    if let (Number::Int(a), Number::Int(b)) = (left, right)
        && let Some(value) = small_arithmetic(op, *a, *b)?
    {
        return Ok(Some(Value::Int(value)));
    }
    let (a, b) = (left.to_big(), right.to_big());
    let (a, b) = (a.as_ref(), b.as_ref());
    Ok(Some(Value::big(match op {
        BinaryOp::Add => a + b,
        BinaryOp::Sub => a - b,
        BinaryOp::Mul => a * b,
        BinaryOp::FloorDiv | BinaryOp::Mod => {
            if b.is_zero() {
                return Err(division_by_zero());
            }
            let (quotient, remainder) = a.div_mod_floor(b);
            if op == BinaryOp::Mod {
                remainder
            } else {
                quotient
            }
        }
        BinaryOp::Pow => {
            if b.is_negative() {
                return float_arithmetic(op, left, right);
            }
            let exponent = b.to_u64().unwrap_or(u64::MAX);
            let trivial = a.bits() <= 1;
            if !trivial && a.bits().saturating_mul(exponent) > MAX_BITS {
                return Err(too_large());
            }
            let exponent = if trivial {
                exponent % 2 + 2 * u64::from(exponent > 0)
            } else {
                exponent
            };
            Pow::pow(a, exponent)
        }
        BinaryOp::BitAnd => a & b,
        BinaryOp::BitOr => a | b,
        BinaryOp::BitXor => a ^ b,
        BinaryOp::Shl | BinaryOp::Shr => {
            if b.is_negative() {
                return Err(value_error("negative shift count"));
            }
            let count = b.to_u64().unwrap_or(u64::MAX);
            if op == BinaryOp::Shr {
                if count > a.bits() {
                    return Ok(Some(Value::Int(if a.sign() == Sign::Minus {
                        -1
                    } else {
                        0
                    })));
                }
                a >> count
            } else {
                if !a.is_zero() && count.saturating_add(a.bits()) > MAX_BITS {
                    return Err(too_large());
                }
                a << if a.is_zero() { 0 } else { count }
            }
        }
        _ => return Ok(None),
    })))
}

/// Returns `None` when the exact result needs more than 64 bits.
fn small_arithmetic(op: BinaryOp, a: i64, b: i64) -> Result<Option<i64>> {
    Ok(match op {
        BinaryOp::Add => a.checked_add(b),
        BinaryOp::Sub => a.checked_sub(b),
        BinaryOp::Mul => a.checked_mul(b),
        BinaryOp::FloorDiv | BinaryOp::Mod => {
            if b == 0 {
                return Err(division_by_zero());
            }
            let Some(quotient) = a.checked_div(b) else {
                return Ok(None);
            };
            let remainder = a % b;
            // Python rounds towards negative infinity, Rust towards zero.
            let adjust = remainder != 0 && (remainder < 0) != (b < 0);
            if op == BinaryOp::FloorDiv {
                Some(quotient - i64::from(adjust))
            } else {
                Some(if adjust { remainder + b } else { remainder })
            }
        }
        BinaryOp::Pow => u32::try_from(b).ok().and_then(|b| a.checked_pow(b)),
        BinaryOp::BitAnd => Some(a & b),
        BinaryOp::BitOr => Some(a | b),
        BinaryOp::BitXor => Some(a ^ b),
        _ => None,
    })
}

fn float_arithmetic(op: BinaryOp, left: &Number<'_>, right: &Number<'_>) -> Result<Option<Value>> {
    let integers = !left.is_float() && !right.is_float();
    if op == BinaryOp::Div && integers && (!left.fits_float() || !right.fits_float()) {
        return divide_big(&left.to_big(), &right.to_big()).map(Some);
    }
    let (a, b) = (left.to_f64()?, right.to_f64()?);
    if matches!(op, BinaryOp::Div | BinaryOp::FloorDiv | BinaryOp::Mod) && b == 0.0 {
        return Err(division_by_zero());
    }
    Ok(Some(Value::Float(match op {
        BinaryOp::Add => a + b,
        BinaryOp::Sub => a - b,
        BinaryOp::Mul => a * b,
        BinaryOp::Div => a / b,
        BinaryOp::Mod => float_mod(a, b),
        BinaryOp::FloorDiv => {
            let quotient = ((a - float_mod(a, b)) / b).round();
            if quotient == 0.0 {
                0.0_f64.copysign(a / b)
            } else {
                quotient
            }
        }
        BinaryOp::Pow => {
            if a == 0.0 && b < 0.0 {
                return Err(raise(
                    "ZeroDivisionError",
                    "0.0 cannot be raised to a negative power",
                ));
            }
            if a < 0.0 && a.is_finite() && b.is_finite() && b.fract() != 0.0 {
                return Err(value_error(
                    "negative number cannot be raised to a fractional power",
                ));
            }
            let result = a.powf(b);
            if result.is_infinite() && a.is_finite() && b.is_finite() {
                return Err(raise("OverflowError", "float result is too large"));
            }
            result
        }
        _ => return Ok(None),
    })))
}

/// Divides integers and rounds the exact quotient once, as Python does.
fn divide_big(a: &BigInt, b: &BigInt) -> Result {
    if b.is_zero() {
        return Err(division_by_zero());
    }
    // Scale the quotient to more bits than a float holds and remember a lost remainder.
    let bits = |number: &BigInt| i64::try_from(number.bits()).unwrap_or(i64::MAX / 4);
    let shift = 66 - (bits(a) - bits(b));
    let (a, b) = if shift >= 0 {
        (a << shift, b.clone())
    } else {
        (a.clone(), b << -shift)
    };
    let (quotient, remainder) = (&a / &b, &a % &b);
    let sticky = if remainder.is_zero() {
        quotient
    } else {
        (quotient << 1_u32) + if a.sign() == b.sign() { 1 } else { -1 }
    };
    let shift = shift + i64::from(!remainder.is_zero());
    let scaled = sticky.to_f64().unwrap_or(0.0);
    // Two steps keep the scale itself inside the float range.
    let half = i32::try_from(-shift / 2).unwrap_or(i32::MIN);
    let rest = i32::try_from(-shift)
        .unwrap_or(i32::MIN)
        .saturating_sub(half);
    let result = scaled * 2_f64.powi(half) * 2_f64.powi(rest);
    if result.is_finite() {
        Ok(Value::Float(result))
    } else {
        Err(raise(
            "OverflowError",
            "integer division result is too large",
        ))
    }
}

fn float_mod(a: f64, b: f64) -> f64 {
    let remainder = a % b;
    if remainder != 0.0 && (remainder < 0.0) != (b < 0.0) {
        remainder + b
    } else if remainder == 0.0 {
        // A zero result takes the sign of the divisor.
        0.0_f64.copysign(b)
    } else {
        remainder
    }
}

fn division_by_zero() -> Box<crate::error::Raise> {
    raise("ZeroDivisionError", "division by zero")
}

fn too_large() -> Box<crate::error::Raise> {
    raise("OverflowError", "integer result is too large")
}

/// Converts a float to an integer, dropping the fraction.
pub fn float_to_int(value: f64) -> Result {
    if value.is_nan() {
        return Err(value_error("cannot convert float NaN to integer"));
    }
    BigInt::from_f64(value.trunc())
        .map(Value::big)
        .ok_or_else(|| raise("OverflowError", "cannot convert float infinity to integer"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn int(op: BinaryOp, a: i64, b: i64) -> String {
        match arithmetic(op, &Number::Int(a), &Number::Int(b)) {
            Ok(Some(Value::Int(value))) => value.to_string(),
            Ok(Some(Value::Big(value))) => value.to_string(),
            other => format!("{other:?}"),
        }
    }

    #[test]
    fn integers_stay_exact() {
        assert_eq!(int(BinaryOp::Add, i64::MAX, 1), "9223372036854775808");
        assert_eq!(
            int(BinaryOp::Sub, 9_007_199_254_740_993, 0),
            "9007199254740993"
        );
        assert_eq!(int(BinaryOp::FloorDiv, i64::MIN, -1), "9223372036854775808");
        assert_eq!(int(BinaryOp::Mod, -7, 3), "2");
        assert_eq!(int(BinaryOp::Mod, 7, -3), "-2");
        assert_eq!(int(BinaryOp::FloorDiv, -7, 2), "-4");
        assert_eq!(int(BinaryOp::Pow, 2, 70), "1180591620717411303424");
        assert_eq!(int(BinaryOp::Pow, -1, 5), "-1");
    }

    #[test]
    fn compares_large_integers_with_floats() {
        let big = Number::Int(9_007_199_254_740_993);
        let float = Number::Float(9_007_199_254_740_992.0);
        assert_eq!(big.compare(&float), Some(Ordering::Greater));
        assert_eq!(float.compare(&big), Some(Ordering::Less));
        assert_eq!(
            Number::Int(1).compare(&Number::Float(1.5)),
            Some(Ordering::Less)
        );
    }
}
