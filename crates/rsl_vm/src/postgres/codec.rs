//! Conversion between values and Postgres types.
//!
//! Columns arrive in the binary format. Parameters are sent as text, so the server itself reads
//! UUIDs, and every other type that the language has no value for.

use std::error::Error;
use std::fmt::Write as _;

use ::bytes::{BufMut, BytesMut};
use tokio_postgres::types::{Format, FromSql, IsNull, Kind, ToSql, Type, to_sql_checked};

use crate::bytes;
use crate::datetime::{self, DAY, DateTime, LAST_DAY, Moment, Zone};
use crate::error::{Raised, type_error};
use crate::format::float_repr;
use crate::json::{self, Style};
use crate::task::Failure;
use crate::value::Value;

type Failed = Box<dyn Error + Sync + Send>;
type Decoded<T> = std::result::Result<T, Failed>;

/// Days from 0001-01-01 to 2000-01-01, where Postgres starts counting.
const EPOCH_DAY: i64 = 730_119;

/// Column of a row.
pub struct Cell(pub Value);

impl<'a> FromSql<'a> for Cell {
    fn from_sql(ty: &Type, raw: &'a [u8]) -> Decoded<Self> {
        decode(ty, raw).map(Self)
    }

    fn from_sql_null(_: &Type) -> Decoded<Self> {
        Ok(Self(Value::None))
    }

    fn accepts(_: &Type) -> bool {
        true
    }
}

/// Parameter in the text format, or `NULL`.
#[derive(Debug)]
pub struct Param(Option<String>);

impl ToSql for Param {
    fn to_sql(&self, _: &Type, out: &mut BytesMut) -> Decoded<IsNull> {
        Ok(match &self.0 {
            Some(text) => {
                out.put_slice(text.as_bytes());
                IsNull::No
            }
            None => IsNull::Yes,
        })
    }

    fn accepts(_: &Type) -> bool {
        true
    }

    fn encode_format(&self, _: &Type) -> Format {
        Format::Text
    }

    to_sql_checked!();
}

// Parameters ------------------------------------------------------------------------------------

/// Converts the arguments of a query to the types that the server expects.
pub fn params(types: &[Type], args: &[Value]) -> std::result::Result<Vec<Param>, Failure> {
    if types.len() != args.len() {
        return Err(Failure::new(
            "TypeError",
            format!(
                "the query has {} parameters, but {} values were given",
                types.len(),
                args.len()
            ),
        ));
    }
    let mut params = Vec::with_capacity(args.len());
    for (index, (ty, value)) in types.iter().zip(args).enumerate() {
        params.push(Param(if matches!(value, Value::None) {
            None
        } else {
            let mut out = String::new();
            encode(&mut out, ty, value).map_err(|raised| {
                let (kind, message) = match raised.raised {
                    Raised::Runtime { kind, message } => (kind, message),
                    Raised::Object(_) => ("TypeError", String::from("cannot convert the value")),
                };
                Failure::new(kind, format!("parameter ${}: {message}", index + 1))
            })?;
            Some(out)
        }));
    }
    Ok(params)
}

fn encode(out: &mut String, ty: &Type, value: &Value) -> crate::error::Result<()> {
    match ty.kind() {
        Kind::Domain(inner) => return encode(out, inner, value),
        Kind::Array(item) => return encode_array(out, item, value),
        _ => {}
    }
    let expected = match *ty {
        Type::BOOL => match value {
            Value::Bool(value) => {
                out.push_str(if *value { "t" } else { "f" });
                return Ok(());
            }
            _ => "bool",
        },
        Type::INT2 | Type::INT4 | Type::INT8 | Type::OID => match value {
            Value::Int(_) | Value::Big(_) => {
                number(out, value);
                return Ok(());
            }
            _ => "int",
        },
        Type::FLOAT4 | Type::FLOAT8 => match value {
            Value::Int(_) | Value::Big(_) | Value::Float(_) => {
                number(out, value);
                return Ok(());
            }
            _ => "float",
        },
        Type::NUMERIC => match value {
            Value::Int(_) | Value::Big(_) | Value::Float(_) => {
                number(out, value);
                return Ok(());
            }
            Value::Str(text) => {
                out.push_str(text);
                return Ok(());
            }
            _ => "int, float, or str",
        },
        Type::JSON | Type::JSONB => {
            match value {
                Value::Str(text) => out.push_str(text),
                value => out.push_str(&json::encode(value, Style::Compact)?),
            }
            return Ok(());
        }
        Type::BYTEA => match value {
            Value::Bytes(data) => {
                out.push_str("\\x");
                out.push_str(&bytes::hex(data, ""));
                return Ok(());
            }
            _ => "bytes",
        },
        Type::DATE | Type::TIME | Type::TIMESTAMP | Type::TIMESTAMPTZ | Type::INTERVAL => {
            match value {
                Value::Str(text) => out.push_str(text),
                value => out.push_str(&moment(ty, value)?),
            }
            return Ok(());
        }
        _ => match value {
            Value::Str(text) => {
                out.push_str(text);
                return Ok(());
            }
            _ => "str",
        },
    };
    Err(type_error(format!(
        "expected `{expected}` for `{}`, found `{}`",
        ty.name(),
        value.type_name()
    )))
}

/// Writes a date, a time, or a length of time for a column of type `ty`.
fn moment(ty: &Type, value: &Value) -> crate::error::Result<String> {
    let found = match value {
        Value::Moment(moment) => Some(&**moment),
        _ => None,
    };
    let expected = match (ty, found) {
        (&Type::TIMESTAMPTZ, Some(Moment::DateTime(it))) if it.zone.is_none() => {
            return Err(type_error(
                "`timestamptz` needs a datetime with a time zone, such as `datetime.now(UTC)`",
            ));
        }
        (&Type::TIMESTAMP, Some(Moment::DateTime(it))) if it.zone.is_some() => {
            return Err(type_error(
                "`timestamp` has no time zone, but the datetime has one; store it in a `timestamptz` column",
            ));
        }
        (&Type::INTERVAL, Some(Moment::Delta(micros))) => {
            let (days, rest) = (micros.div_euclid(DAY), micros.rem_euclid(DAY));
            return Ok(format!("{days} days {rest} microseconds"));
        }
        (&Type::TIMESTAMPTZ | &Type::TIMESTAMP, Some(moment @ Moment::DateTime(_)))
        | (&Type::DATE, Some(moment @ Moment::Date(_)))
        | (&Type::TIME, Some(moment @ Moment::Time(_))) => {
            return Ok(moment.iso().unwrap_or_default());
        }
        (&Type::TIMESTAMPTZ | &Type::TIMESTAMP, _) => "datetime",
        (&Type::DATE, _) => "date",
        (&Type::TIME, _) => "time",
        _ => "timedelta",
    };
    Err(type_error(format!(
        "expected `{expected}` for `{}`, found `{}`",
        ty.name(),
        value.type_name()
    )))
}

fn number(out: &mut String, value: &Value) {
    let _ = match value {
        Value::Int(value) => write!(out, "{value}"),
        Value::Big(value) => write!(out, "{value}"),
        Value::Float(value) if value.is_nan() => write!(out, "NaN"),
        Value::Float(value) if value.is_infinite() => {
            let sign = if *value < 0.0 { "-" } else { "" };
            write!(out, "{sign}Infinity")
        }
        Value::Float(value) => write!(out, "{}", float_repr(*value)),
        _ => Ok(()),
    };
}

fn encode_array(out: &mut String, item: &Type, value: &Value) -> crate::error::Result<()> {
    let borrowed;
    let items = match value {
        Value::List(items) => {
            borrowed = items.borrow();
            borrowed.as_slice()
        }
        Value::Tuple(items) => items.as_slice(),
        other => {
            return Err(type_error(format!(
                "expected `list` for `{}[]`, found `{}`",
                item.name(),
                other.type_name()
            )));
        }
    };
    out.push('{');
    for (index, value) in items.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        match value {
            Value::None => out.push_str("NULL"),
            Value::List(_) | Value::Tuple(_) => encode_array(out, item, value)?,
            value => {
                let mut text = String::new();
                encode(&mut text, item, value)?;
                out.push('"');
                for char in text.chars() {
                    if matches!(char, '"' | '\\') {
                        out.push('\\');
                    }
                    out.push(char);
                }
                out.push('"');
            }
        }
    }
    out.push('}');
    Ok(())
}

// Columns ---------------------------------------------------------------------------------------

fn decode(ty: &Type, raw: &[u8]) -> Decoded<Value> {
    match ty.kind() {
        Kind::Domain(inner) => return decode(inner, raw),
        Kind::Array(item) => return decode_array(item, raw),
        Kind::Enum(_) => return text(raw),
        _ => {}
    }
    Ok(match *ty {
        Type::BOOL => Value::Bool(raw.first().is_some_and(|byte| *byte != 0)),
        Type::INT2 => Value::Int(i16::from_be_bytes(fixed(raw)?).into()),
        Type::INT4 => Value::Int(i32::from_be_bytes(fixed(raw)?).into()),
        Type::INT8 => Value::Int(i64::from_be_bytes(fixed(raw)?)),
        Type::OID => Value::Int(u32::from_be_bytes(fixed(raw)?).into()),
        Type::FLOAT4 => Value::Float(f32::from_be_bytes(fixed(raw)?).into()),
        Type::FLOAT8 => Value::Float(f64::from_be_bytes(fixed(raw)?)),
        Type::TEXT | Type::VARCHAR | Type::BPCHAR | Type::NAME | Type::UNKNOWN => text(raw)?,
        Type::JSON => decode_json(raw)?,
        // The first byte is the version of the format.
        Type::JSONB => decode_json(raw.get(1..).unwrap_or_default())?,
        Type::UUID => Value::str(uuid(u128::from_be_bytes(fixed(raw)?))),
        Type::NUMERIC => Value::str(numeric(raw)?),
        Type::DATE => {
            let days = i64::from(i32::from_be_bytes(fixed(raw)?)) + EPOCH_DAY;
            if !(0..=LAST_DAY).contains(&days) {
                return Err(does_not_fit("date"));
            }
            datetime::value(Moment::Date(days))
        }
        Type::TIME => {
            let micros = i64::from_be_bytes(fixed(raw)?);
            if micros >= DAY {
                return Err(does_not_fit("time"));
            }
            datetime::value(Moment::Time(micros))
        }
        Type::TIMESTAMP => datetime(i64::from_be_bytes(fixed(raw)?), None)?,
        Type::TIMESTAMPTZ => datetime(i64::from_be_bytes(fixed(raw)?), Some(Zone::UTC))?,
        Type::INTERVAL => interval(raw)?,
        Type::BYTEA => bytes::value(raw.to_vec()),
        Type::VOID => Value::None,
        _ if ty.name() == "citext" => text(raw)?,
        _ => {
            return Err(format!(
                "type `{}` is not supported, add `::text` to the column",
                ty.name()
            )
            .into());
        }
    })
}

fn fixed<const N: usize>(raw: &[u8]) -> Decoded<[u8; N]> {
    raw.try_into()
        .map_err(|_| "unexpected length of a column".into())
}

fn text(raw: &[u8]) -> Decoded<Value> {
    Ok(Value::str(std::str::from_utf8(raw)?))
}

fn decode_json(raw: &[u8]) -> Decoded<Value> {
    json::decode(std::str::from_utf8(raw)?).map_err(|raised| match raised.raised {
        Raised::Runtime { message, .. } => message.into(),
        Raised::Object(_) => "invalid JSON".into(),
    })
}

/// Takes bytes from the front of a message.
fn take<const N: usize>(raw: &mut &[u8]) -> Decoded<[u8; N]> {
    let (head, rest) = raw
        .split_first_chunk::<N>()
        .ok_or("a column ended too early")?;
    *raw = rest;
    Ok(*head)
}

fn decode_array(item: &Type, mut raw: &[u8]) -> Decoded<Value> {
    let depth = i32::from_be_bytes(take(&mut raw)?);
    // A flag about `NULL` items and the type of the items, which is known already.
    take::<8>(&mut raw)?;
    let mut lengths = Vec::new();
    for _ in 0..depth {
        let length = i32::from_be_bytes(take(&mut raw)?);
        lengths.push(usize::try_from(length)?);
        // The index of the first item.
        take::<4>(&mut raw)?;
    }
    if lengths.is_empty() {
        return Ok(Value::list(Vec::new()));
    }
    decode_items(item, &lengths, &mut raw)
}

fn decode_items(item: &Type, lengths: &[usize], raw: &mut &[u8]) -> Decoded<Value> {
    let Some((length, inner)) = lengths.split_first() else {
        let Ok(size) = usize::try_from(i32::from_be_bytes(take(raw)?)) else {
            return Ok(Value::None);
        };
        let (head, rest) = raw
            .split_at_checked(size)
            .ok_or("a column ended too early")?;
        *raw = rest;
        return decode(item, head);
    };
    let items = (0..*length)
        .map(|_| decode_items(item, inner, raw))
        .collect::<Decoded<_>>()?;
    Ok(Value::list(items))
}

fn uuid(value: u128) -> String {
    let digits = format!("{value:032x}");
    format!(
        "{}-{}-{}-{}-{}",
        &digits[..8],
        &digits[8..12],
        &digits[12..16],
        &digits[16..20],
        &digits[20..]
    )
}

/// Writes a decimal number with all its digits.
fn numeric(mut raw: &[u8]) -> Decoded<String> {
    let count = u16::from_be_bytes(take(&mut raw)?);
    let weight = i16::from_be_bytes(take(&mut raw)?);
    let sign = u16::from_be_bytes(take(&mut raw)?);
    let scale = usize::from(u16::from_be_bytes(take(&mut raw)?));
    let mut out = String::new();
    match sign {
        0 => {}
        0x4000 => out.push('-'),
        0xD000 => return Ok("Infinity".to_string()),
        0xF000 => return Ok("-Infinity".to_string()),
        _ => return Ok("NaN".to_string()),
    }
    // Every group holds four digits. The first one stands `weight` groups before the point.
    let groups = (0..count)
        .map(|_| take(&mut raw).map(u16::from_be_bytes))
        .collect::<Decoded<Vec<_>>>()?;
    let group = |position: i32| {
        usize::try_from(position)
            .ok()
            .and_then(|position| groups.get(position))
            .copied()
            .unwrap_or(0)
    };
    let weight = i32::from(weight);
    if weight < 0 {
        out.push('0');
    }
    for position in 0..=weight {
        let _ = if position == 0 {
            write!(out, "{}", group(position))
        } else {
            write!(out, "{:04}", group(position))
        };
    }
    if scale > 0 {
        out.push('.');
        let mut digits = String::new();
        let mut position = weight + 1;
        while digits.len() < scale {
            let _ = write!(digits, "{:04}", group(position));
            position += 1;
        }
        out.push_str(&digits[..scale]);
    }
    Ok(out)
}

/// Microseconds since 0001-01-01 of a time that Postgres counts from 2000-01-01.
fn datetime(micros: i64, zone: Option<Zone>) -> Decoded<Value> {
    let local = micros
        .checked_add(EPOCH_DAY * DAY)
        .filter(|local| DateTime::in_range(*local))
        .ok_or_else(|| does_not_fit("datetime"))?;
    Ok(datetime::value(Moment::DateTime(DateTime {
        zone,
        ..DateTime::naive(local)
    })))
}

/// Reads an interval. A month has no fixed length, so it cannot be a `timedelta`.
fn interval(mut raw: &[u8]) -> Decoded<Value> {
    let micros = i64::from_be_bytes(take(&mut raw)?);
    let days = i32::from_be_bytes(take(&mut raw)?);
    let months = i32::from_be_bytes(take(&mut raw)?);
    let total = i64::from(days)
        .checked_mul(DAY)
        .and_then(|total| total.checked_add(micros));
    let total = total.filter(|total| months == 0 && *total != i64::MIN);
    let total = total.ok_or_else(|| does_not_fit("timedelta"))?;
    Ok(datetime::value(Moment::Delta(total)))
}

/// Error about `infinity`, dates before our era, and intervals with months.
fn does_not_fit(name: &str) -> Failed {
    format!("a value does not fit `{name}`, add `::text` to the column").into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_dates() {
        let shown = |ty: &Type, raw: &[u8]| match decode(ty, raw) {
            Ok(Value::Moment(moment)) => moment.text(),
            Ok(_) => "another value".to_string(),
            Err(error) => error.to_string(),
        };
        let date = |days: i32| shown(&Type::DATE, &days.to_be_bytes());
        assert_eq!(date(0), "2000-01-01");
        assert_eq!(date(59), "2000-02-29");
        assert_eq!(date(-10_958), "1969-12-31");
        let error = "a value does not fit `date`, add `::text` to the column";
        for days in [-730_120, i32::MAX, i32::MIN] {
            assert_eq!(date(days), error);
        }
        let aware = shown(&Type::TIMESTAMPTZ, &(-1_i64).to_be_bytes());
        assert_eq!(aware, "1999-12-31 23:59:59.999999+00:00");
        let naive = shown(&Type::TIMESTAMP, &3_600_000_000_i64.to_be_bytes());
        assert_eq!(naive, "2000-01-01 01:00:00");
        assert!(decode(&Type::TIMESTAMP, &i64::MAX.to_be_bytes()).is_err());
    }

    #[test]
    fn writes_decimals() {
        let numeric = |weight: i16, sign: u16, scale: u16, groups: &[u16]| {
            let mut raw = Vec::new();
            raw.extend((groups.len() as u16).to_be_bytes());
            raw.extend(weight.to_be_bytes());
            raw.extend(sign.to_be_bytes());
            raw.extend(scale.to_be_bytes());
            raw.extend(groups.iter().flat_map(|group| group.to_be_bytes()));
            super::numeric(&raw).unwrap_or_default()
        };
        assert_eq!(numeric(0, 0, 0, &[]), "0");
        assert_eq!(numeric(0, 0, 2, &[12, 5000]), "12.50");
        assert_eq!(numeric(1, 0x4000, 0, &[1, 2]), "-10002");
        assert_eq!(numeric(-2, 0, 8, &[1234]), "0.00001234");
        assert_eq!(numeric(2, 0, 1, &[7]), "700000000.0");
    }

    #[test]
    fn writes_arrays() {
        let items = vec![
            Value::str("a\"b\\"),
            Value::None,
            Value::str(""),
            Value::str("x, y"),
        ];
        let mut out = String::new();
        let encoded = encode(&mut out, &Type::TEXT_ARRAY, &Value::list(items));
        assert!(encoded.is_ok());
        assert_eq!(out, r#"{"a\"b\\",NULL,"","x, y"}"#);
        assert!(encode(&mut out, &Type::INT4, &Value::str("1")).is_err());
    }
}
