//! Types of the modules `datetime` and `zoneinfo`.

use std::cmp::Ordering;
use std::rc::Rc;
use std::sync::Arc;

use jiff::tz::TimeZone;
use rsl_bytecode::{BinaryOp, Moment as Kind};

use crate::builtins::{given, integer, natives, option, text};
use crate::error::{Raise, Result, raise, type_error, value_error};
use crate::number::Number;
use crate::value::{BuiltinType, Native, Value};

mod calendar;
mod text;

pub use calendar::{DAY, DateTime, LAST_DAY, Zone};
use calendar::{SECOND, UNIX_DAY, checked_days, civil_of, days_of, iso_week, scale, weekday};
pub use text::{parse_date, parse_datetime, parse_time};

/// Units of a `timedelta` in microseconds, in the order of the arguments.
const UNITS: [i64; 7] = [DAY, SECOND, 1, 1000, 60 * SECOND, 3600 * SECOND, 7 * DAY];

/// Value of the module `datetime`.
#[derive(Clone, Debug)]
pub enum Moment {
    /// `datetime`
    DateTime(DateTime),
    /// `date`, as days since 0001-01-01.
    Date(i64),
    /// `time`, as microseconds since midnight.
    Time(i64),
    /// `timedelta`, as microseconds.
    Delta(i64),
    /// `timezone` or `ZoneInfo`
    Zone(Zone),
}

impl Moment {
    /// Type of the value.
    pub const fn kind(&self) -> Kind {
        match self {
            Self::DateTime(_) => Kind::DateTime,
            Self::Date(_) => Kind::Date,
            Self::Time(_) => Kind::Time,
            Self::Delta(_) => Kind::Delta,
            Self::Zone(Zone::Fixed(..)) => Kind::Zone,
            Self::Zone(Zone::Region(_)) => Kind::ZoneInfo,
        }
    }

    /// Only an empty `timedelta` is false.
    pub const fn is_truthy(&self) -> bool {
        !matches!(self, Self::Delta(0))
    }

    /// Number that is the same for equal values.
    pub fn hash(&self) -> i64 {
        match self {
            Self::DateTime(it) if it.zone.is_some() => {
                let first = DateTime {
                    later: false,
                    ..it.clone()
                };
                first.utc()
            }
            Self::DateTime(it) => it.local,
            Self::Date(value) => value + 1,
            Self::Time(value) | Self::Delta(value) => value ^ 0x7469_6d65,
            Self::Zone(Zone::Fixed(seconds, _)) => i64::from(*seconds) ^ 0x7a6f_6e65,
            Self::Zone(Zone::Region(zone)) => {
                let name = zone.iana_name().unwrap_or_default().bytes();
                name.fold(7, |hash, byte| {
                    hash.wrapping_mul(31).wrapping_add(i64::from(byte))
                })
            }
        }
    }

    /// Text that `str` gives, and `json.dumps` for dates and times.
    pub fn text(&self) -> String {
        match self {
            Self::DateTime(it) => text::datetime(it, " ", "auto").unwrap_or_default(),
            Self::Delta(micros) => text::delta(*micros),
            Self::Zone(zone) => zone.to_string(),
            _ => self.iso().unwrap_or_default(),
        }
    }

    /// Text in ISO 8601, for the types that have one.
    pub fn iso(&self) -> Option<String> {
        match self {
            Self::DateTime(it) => text::datetime(it, "T", "auto"),
            Self::Date(days) => Some(text::date(*days)),
            Self::Time(micros) => text::time(*micros, "auto"),
            _ => None,
        }
    }

    /// Reads ISO 8601 text as a value of the given type.
    pub fn from_iso(kind: Kind, text: &str) -> Option<Self> {
        match kind {
            Kind::DateTime => parse_datetime(text).and_then(checked).map(Self::DateTime),
            Kind::Date => parse_date(text).map(Self::Date),
            Kind::Time => parse_time(text).map(Self::Time),
            _ => None,
        }
    }

    /// Text that creates the value.
    pub fn repr(&self) -> String {
        let name = self.kind().name();
        match self {
            Self::DateTime(it) => {
                let (year, month, day) = civil_of(it.local.div_euclid(DAY));
                let clock = clock(it.local.rem_euclid(DAY));
                let later = if it.later { ", fold=1" } else { "" };
                let zone = it
                    .zone
                    .as_ref()
                    .map(|zone| format!(", tzinfo={}", Self::Zone(zone.clone()).repr()));
                let zone = zone.unwrap_or_default();
                format!("datetime.{name}({year}, {month}, {day}, {clock}{later}{zone})")
            }
            Self::Date(days) => {
                let (year, month, day) = civil_of(*days);
                format!("datetime.{name}({year}, {month}, {day})")
            }
            Self::Time(micros) => format!("datetime.{name}({})", clock(*micros)),
            Self::Delta(micros) => {
                let parts = [
                    ("days", micros.div_euclid(DAY)),
                    ("seconds", micros.rem_euclid(DAY) / SECOND),
                    ("microseconds", micros.rem_euclid(SECOND)),
                ];
                let parts: Vec<String> = parts
                    .iter()
                    .filter(|(_, value)| *value != 0)
                    .map(|(name, value)| format!("{name}={value}"))
                    .collect();
                let parts = if parts.is_empty() {
                    "0".to_string()
                } else {
                    parts.join(", ")
                };
                format!("datetime.{name}({parts})")
            }
            Self::Zone(Zone::Fixed(0, None)) => "datetime.timezone.utc".to_string(),
            Self::Zone(Zone::Fixed(seconds, name)) => {
                let offset = Self::Delta(i64::from(*seconds) * SECOND).repr();
                let name = name
                    .as_ref()
                    .map(|name| format!(", {}", crate::format::str_repr(name)));
                format!("datetime.timezone({offset}{})", name.unwrap_or_default())
            }
            Self::Zone(zone @ Zone::Region(_)) => {
                let key = crate::format::str_repr(&zone.to_string());
                format!("zoneinfo.{name}(key={key})")
            }
        }
    }

    /// Writes the value in a format such as `%d.%m.%Y`.
    pub fn format(&self, format: &str) -> Result<String> {
        let moment = match self {
            Self::DateTime(it) => it.clone(),
            Self::Date(days) => DateTime::naive(days * DAY),
            // Python uses the first day of 1900 for a time without a date.
            Self::Time(micros) => DateTime::naive(days_of(1900, 1, 1) * DAY + micros),
            _ => {
                return Err(type_error(format!(
                    "`{}` does not take a format",
                    self.kind()
                )));
            }
        };
        text::format(&moment, format).map_err(value_error)
    }
}

impl PartialEq for Moment {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Zone(a), Self::Zone(b)) => a == b,
            (Self::DateTime(a), Self::DateTime(b)) => a.same(b),
            _ => order(self, other) == Some(Ordering::Equal),
        }
    }
}

/// Hours, minutes, and the rest when it is not zero.
fn clock(micros: i64) -> String {
    let seconds = micros / SECOND;
    let (hour, minute, second) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    let mut out = format!("{hour}, {minute}");
    let rest = micros % SECOND;
    if second != 0 || rest != 0 {
        out.push_str(&format!(", {second}"));
    }
    if rest != 0 {
        out.push_str(&format!(", {rest}"));
    }
    out
}

/// Compares two values, or returns `None` when they have no order.
pub fn order(left: &Moment, right: &Moment) -> Option<Ordering> {
    match (left, right) {
        (Moment::DateTime(a), Moment::DateTime(b)) => a.order(b),
        (Moment::Date(a), Moment::Date(b))
        | (Moment::Time(a), Moment::Time(b))
        | (Moment::Delta(a), Moment::Delta(b)) => Some(a.cmp(b)),
        _ => None,
    }
}

/// Explains why two values have no order.
pub fn no_order(left: &Moment, right: &Moment) -> Box<Raise> {
    if let (Moment::DateTime(_), Moment::DateTime(_)) = (left, right) {
        return mixed("compare");
    }
    type_error(format!(
        "cannot compare `{}` and `{}`",
        left.kind(),
        right.kind()
    ))
}

fn mixed(action: &str) -> Box<Raise> {
    type_error(format!(
        "cannot {action} a datetime with a time zone and one without it"
    ))
}

/// Puts a value into its object.
pub fn value(moment: Moment) -> Value {
    Value::Moment(Rc::new(moment))
}

/// Object with UTC.
pub fn utc() -> Value {
    value(Moment::Zone(Zone::UTC))
}

fn out_of_range() -> Box<Raise> {
    raise("OverflowError", "date value out of range")
}

fn checked(moment: DateTime) -> Option<DateTime> {
    DateTime::in_range(moment.local).then_some(moment)
}

fn datetime_value(moment: DateTime) -> Result {
    let moment = checked(moment).ok_or_else(out_of_range)?;
    Ok(value(Moment::DateTime(moment)))
}

fn date_value(days: i64) -> Result {
    if !(0..=LAST_DAY).contains(&days) {
        return Err(out_of_range());
    }
    Ok(value(Moment::Date(days)))
}

fn delta_value(micros: Option<i64>) -> Result {
    // The lowest number has no opposite.
    let micros = micros.filter(|micros| *micros != i64::MIN);
    let micros = micros.ok_or_else(|| raise("OverflowError", "timedelta is too large"))?;
    Ok(value(Moment::Delta(micros)))
}

/// Applies an operator, or returns `None` when it does not fit the types.
pub fn arithmetic(op: BinaryOp, left: &Value, right: &Value) -> Result<Option<Value>> {
    use BinaryOp::{Add, Div, FloorDiv, Mod, Mul, Sub};
    use Moment::{Date, DateTime as At, Delta};
    let zero =
        |by: i64| (by == 0).then(|| raise("ZeroDivisionError", "timedelta is divided by zero"));
    let result = match (op, left, right) {
        (_, Value::Moment(a), Value::Moment(b)) => match (op, &**a, &**b) {
            (Add | Sub, At(it), Delta(delta)) | (Add, Delta(delta), At(it)) => {
                let local = if op == Add {
                    it.local.checked_add(*delta)
                } else {
                    it.local.checked_sub(*delta)
                };
                datetime_value(DateTime {
                    local: local.ok_or_else(out_of_range)?,
                    zone: it.zone.clone(),
                    later: false,
                })
            }
            (Add, Date(days), Delta(delta)) | (Add, Delta(delta), Date(days)) => {
                date_value(days + delta.div_euclid(DAY))
            }
            // Python moves a date by whole days, rounded down before the sign is changed.
            (Sub, Date(days), Delta(delta)) => date_value(days - delta.div_euclid(DAY)),
            (Sub, At(a), At(b)) => delta_value(Some(a.since(b).ok_or_else(|| mixed("subtract"))?)),
            (Sub, Date(a), Date(b)) => delta_value(Some((a - b) * DAY)),
            (Add, Delta(a), Delta(b)) => delta_value(a.checked_add(*b)),
            (Sub, Delta(a), Delta(b)) => delta_value(a.checked_sub(*b)),
            (Div | FloorDiv | Mod, Delta(_), Delta(b)) if let Some(raised) = zero(*b) => {
                Err(raised)
            }
            (Div, Delta(a), Delta(b)) => Ok(Value::Float(*a as f64 / *b as f64)),
            (FloorDiv, Delta(a), Delta(b)) => Ok(Value::Int(floor_div(*a, *b))),
            (Mod, Delta(a), Delta(b)) => delta_value(Some(a - floor_div(*a, *b) * b)),
            _ => return Ok(None),
        },
        (Mul, Value::Moment(delta), number) | (Mul, number, Value::Moment(delta)) => {
            let (Delta(micros), Some(number)) = (&**delta, number.number()) else {
                return Ok(None);
            };
            delta_value(match number {
                Number::Int(number) => micros.checked_mul(number),
                Number::Float(number) => scale(*micros, number, false),
                Number::Big(_) => None,
            })
        }
        (Div | FloorDiv, Value::Moment(delta), number) => {
            let (Delta(micros), Some(number)) = (&**delta, number.number()) else {
                return Ok(None);
            };
            match number {
                Number::Int(by) if let Some(raised) = zero(by) => Err(raised),
                Number::Int(by) if op == FloorDiv => delta_value(Some(floor_div(*micros, by))),
                Number::Int(by) => {
                    let exact = calendar::divide((*micros).into(), by.into());
                    delta_value(i64::try_from(exact).ok())
                }
                Number::Float(0.0) if op == Div => {
                    Err(raise("ZeroDivisionError", "timedelta is divided by zero"))
                }
                Number::Float(by) if op == Div => delta_value(scale(*micros, by, true)),
                _ => return Ok(None),
            }
        }
        _ => return Ok(None),
    };
    result.map(Some)
}

const fn floor_div(a: i64, b: i64) -> i64 {
    let quotient = a.wrapping_div(b);
    if a % b != 0 && (a < 0) != (b < 0) {
        quotient - 1
    } else {
        quotient
    }
}

/// Returns a `timedelta` with the opposite sign.
pub fn negate(moment: &Moment) -> Option<Value> {
    match moment {
        Moment::Delta(micros) => Some(value(Moment::Delta(micros.saturating_neg()))),
        _ => None,
    }
}

/// Returns a `timedelta` without its sign.
pub fn absolute(moment: &Moment) -> Option<Value> {
    match moment {
        Moment::Delta(micros) => Some(value(Moment::Delta(micros.saturating_abs()))),
        _ => None,
    }
}

// Types -----------------------------------------------------------------------------------------

/// Contents of the module `datetime`.
pub fn constants() -> Vec<(&'static str, Value)> {
    let mut items = vec![("UTC", utc())];
    for kind in Kind::ALL {
        if kind != Kind::ZoneInfo {
            items.push((kind.name(), Value::Type(BuiltinType::of_moment(kind))));
        }
    }
    items
}

/// Finds the function that creates values of a type.
pub fn constructor(kind: BuiltinType) -> Option<&'static Native> {
    let name = kind.moment()?.name();
    CONSTRUCTORS.iter().find(|native| native.name == name)
}

/// Finds a method of a value.
pub const fn methods(kind: Kind) -> &'static [Native] {
    match kind {
        Kind::DateTime => DATETIME,
        Kind::Date => DATE,
        Kind::Time => TIME,
        Kind::Delta => DELTA,
        Kind::Zone | Kind::ZoneInfo => &[],
    }
}

/// Reads a name that the type itself has, such as `datetime.now`.
pub fn static_attribute(kind: Kind, name: &str) -> Option<Value> {
    let functions = match kind {
        Kind::DateTime => DATETIME_STATIC,
        Kind::Date => DATE_STATIC,
        Kind::Time => TIME_STATIC,
        _ => &[],
    };
    if let Some(native) = functions.iter().find(|native| native.name == name) {
        return Some(Value::Native(native));
    }
    let moment = match (kind, name) {
        (Kind::DateTime, "min") => Moment::DateTime(DateTime::naive(0)),
        (Kind::DateTime, "max") => Moment::DateTime(DateTime::naive((LAST_DAY + 1) * DAY - 1)),
        (Kind::Date, "min") => Moment::Date(0),
        (Kind::Date, "max") => Moment::Date(LAST_DAY),
        (Kind::Time, "min") => Moment::Time(0),
        (Kind::Time, "max") => Moment::Time(DAY - 1),
        (Kind::Delta, "min") => Moment::Delta(-i64::MAX),
        (Kind::Delta, "max") => Moment::Delta(i64::MAX),
        (Kind::Zone, "utc") => Moment::Zone(Zone::UTC),
        _ => return None,
    };
    Some(value(moment))
}

/// Reads a field of a value.
pub fn field(moment: &Moment, name: &str) -> Option<Value> {
    let (days, micros) = match moment {
        Moment::DateTime(it) => (
            Some(it.local.div_euclid(DAY)),
            Some(it.local.rem_euclid(DAY)),
        ),
        Moment::Date(days) => (Some(*days), None),
        Moment::Time(micros) => (None, Some(*micros)),
        Moment::Delta(micros) => {
            return Some(Value::Int(match name {
                "days" => micros.div_euclid(DAY),
                "seconds" => micros.rem_euclid(DAY) / SECOND,
                "microseconds" => micros.rem_euclid(SECOND),
                _ => return None,
            }));
        }
        Moment::Zone(zone @ Zone::Region(_)) if name == "key" => {
            return Some(Value::str(zone.to_string()));
        }
        Moment::Zone(_) => return None,
    };
    let number = match name {
        "year" => civil_of(days?).0,
        "month" => civil_of(days?).1,
        "day" => civil_of(days?).2,
        "hour" => micros? / (3600 * SECOND),
        "minute" => micros? / (60 * SECOND) % 60,
        "second" => micros? / SECOND % 60,
        "microsecond" => micros? % SECOND,
        _ => {
            let Moment::DateTime(it) = moment else {
                return None;
            };
            return match name {
                "tzinfo" => Some(zone_value(it.zone.clone())),
                "fold" => Some(Value::Int(it.later.into())),
                _ => None,
            };
        }
    };
    Some(Value::Int(number))
}

fn zone_value(zone: Option<Zone>) -> Value {
    zone.map_or(Value::None, |zone| value(Moment::Zone(zone)))
}

// Arguments -------------------------------------------------------------------------------------

fn wrong(expected: &str, found: &Value) -> Box<Raise> {
    type_error(format!(
        "expected `{expected}`, found `{}`",
        found.type_name()
    ))
}

fn this_datetime(args: &[Value]) -> Result<&DateTime> {
    if let Value::Moment(moment) = &args[0]
        && let Moment::DateTime(it) = &**moment
    {
        return Ok(it);
    }
    Err(wrong("datetime", &args[0]))
}

/// Day number of a `date` or a `datetime`.
fn this_day(args: &[Value]) -> Result<i64> {
    if let Value::Moment(moment) = &args[0] {
        match &**moment {
            Moment::DateTime(it) => return Ok(it.local.div_euclid(DAY)),
            Moment::Date(days) => return Ok(*days),
            _ => {}
        }
    }
    Err(wrong("date", &args[0]))
}

fn this_time(value: &Value) -> Result<i64> {
    if let Value::Moment(moment) = value
        && let Moment::Time(micros) = &**moment
    {
        return Ok(*micros);
    }
    Err(wrong("time", value))
}

fn this_delta(value: &Value) -> Result<i64> {
    if let Value::Moment(moment) = value
        && let Moment::Delta(micros) = &**moment
    {
        return Ok(*micros);
    }
    Err(wrong("timedelta", value))
}

/// Reads a time zone that may be missing or `None`.
fn zone(args: &[Value], index: usize) -> Result<Option<Zone>> {
    let Some(value) = option(args, index) else {
        return Ok(None);
    };
    if let Value::Moment(moment) = value
        && let Moment::Zone(zone) = &**moment
    {
        return Ok(Some(zone.clone()));
    }
    Err(wrong("timezone", value))
}

/// Reads a part of a date, or keeps the old one.
fn part(args: &[Value], index: usize, name: &str, old: i64) -> Result<i64> {
    given(args, index).map_or(Ok(old), |value| integer(value, name))
}

/// Reads year, month, and day, which start at `index`.
fn day_part(args: &[Value], index: usize, old: (i64, i64, i64)) -> Result<i64> {
    let year = part(args, index, "year", old.0)?;
    let month = part(args, index + 1, "month", old.1)?;
    let day = part(args, index + 2, "day", old.2)?;
    checked_days(year, month, day).map_err(value_error)
}

/// Reads hour, minute, second, and microsecond, which start at `index`.
fn time_part(args: &[Value], index: usize, old: i64) -> Result<i64> {
    let parts = [
        ("hour", 24, 3600 * SECOND),
        ("minute", 60, 60 * SECOND),
        ("second", 60, SECOND),
        ("microsecond", SECOND, 1),
    ];
    let mut total = 0;
    for (offset, (name, limit, unit)) in parts.into_iter().enumerate() {
        let value = part(args, index + offset, name, old / unit % limit)?;
        if !(0..limit).contains(&value) {
            return Err(value_error(format!("{name} must be in 0..{}", limit - 1)));
        }
        total += value * unit;
    }
    Ok(total)
}

fn fold(args: &[Value], index: usize, old: bool) -> Result<bool> {
    match part(args, index, "fold", old.into())? {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(value_error("fold must be either 0 or 1")),
    }
}

/// Reads a Unix time as microseconds since 0001-01-01.
fn unix(value: &Value) -> Result<i64> {
    let micros = match value.number() {
        Some(Number::Int(seconds)) => seconds.checked_mul(SECOND),
        Some(Number::Float(seconds)) if seconds.abs() < 1e12 => {
            let fraction = (seconds.fract() * 1e6).round_ties_even();
            Some(seconds.trunc() as i64 * SECOND + fraction as i64)
        }
        Some(Number::Float(seconds)) if seconds.is_nan() => {
            return Err(value_error("cannot convert float NaN to integer"));
        }
        Some(_) => None,
        None => return Err(wrong("float", value)),
    };
    micros
        .and_then(|micros| micros.checked_add(UNIX_DAY * DAY))
        .filter(|micros| DateTime::in_range(*micros))
        .ok_or_else(|| value_error("timestamp is out of range"))
}

fn system_zone() -> Zone {
    Zone::Region(TimeZone::system())
}

/// Moves a time in UTC to a zone, or to the clock of this computer without one.
fn local_time(utc: i64, zone: Option<Zone>) -> DateTime {
    zone.map_or_else(
        || DateTime {
            zone: None,
            ..system_zone().localize(utc)
        },
        |zone| zone.localize(utc),
    )
}

fn iso_error(kind: Kind, text: &str) -> Box<Raise> {
    value_error(format!(
        "invalid isoformat string for `{kind}`: {}",
        crate::format::str_repr(text)
    ))
}

fn timespec(args: &[Value], index: usize) -> Result<String> {
    let found = option(args, index).map(|value| text(value, "timespec"));
    Ok(found
        .transpose()?
        .map_or_else(|| "auto".to_string(), |text| text.to_string()))
}

fn unknown_timespec() -> Box<Raise> {
    value_error("unknown timespec value")
}

// Functions -------------------------------------------------------------------------------------

static CONSTRUCTORS: &[Native] = natives! {
    "ZoneInfo"("key") 1 |_, args| {
        let key = text(&args[0], "ZoneInfo()")?;
        let zone = TimeZone::get(&key).map_err(|_| {
            raise("KeyError", format!("No time zone found with key {}", &**key))
        })?;
        Ok(value(Moment::Zone(Zone::Region(zone))))
    };
    "date"("year", "month", "day") 3 |_, args| {
        day_part(args, 0, (1, 1, 1)).map(|days| value(Moment::Date(days)))
    };
    "datetime"(
        "year", "month", "day", "hour", "minute", "second", "microsecond", "tzinfo", "fold"
    ) 3 |_, args| {
        let days = day_part(args, 0, (1, 1, 1))?;
        datetime_value(DateTime {
            local: days * DAY + time_part(args, 3, 0)?,
            zone: zone(args, 7)?,
            later: fold(args, 8, false)?,
        })
    };
    "time"("hour", "minute", "second", "microsecond") 0 |_, args| {
        time_part(args, 0, 0).map(|micros| value(Moment::Time(micros)))
    };
    "timedelta"(
        "days", "seconds", "microseconds", "milliseconds", "minutes", "hours", "weeks"
    ) 0 |_, args| {
        let mut whole = 0_i128;
        // Fractions are rounded once, after all of them are added.
        let mut rest = 0.0;
        for (index, unit) in UNITS.into_iter().enumerate() {
            let Some(value) = given(args, index) else {
                continue;
            };
            match value.number() {
                Some(Number::Int(value)) => whole += i128::from(value) * i128::from(unit),
                Some(Number::Float(value)) if value.abs() < 1e19 => {
                    let micros = value * unit as f64;
                    whole += micros.trunc() as i128;
                    rest += micros.fract();
                }
                Some(_) => return delta_value(None),
                None => return Err(wrong("float", value)),
            }
        }
        delta_value(i64::try_from(whole + rest.round_ties_even() as i128).ok())
    };
    "timezone"("offset", "name") 1 |_, args| {
        let micros = this_delta(&args[0])?;
        if micros.abs() >= DAY || micros % SECOND != 0 {
            return Err(value_error("the offset must be less than a day, in whole seconds"));
        }
        let name = given(args, 1)
            .map(|name| text(name, "timezone()").map(|name| Arc::from(&**name)))
            .transpose()?;
        let seconds = i32::try_from(micros / SECOND).unwrap_or(0);
        Ok(value(Moment::Zone(Zone::Fixed(seconds, name))))
    };
};

static DATETIME_STATIC: &[Native] = natives! {
    "combine"("date", "time", "tzinfo") 2 |_, args| {
        datetime_value(DateTime {
            local: this_day(args)? * DAY + this_time(&args[1])?,
            zone: zone(args, 2)?,
            later: false,
        })
    };
    "fromisoformat"("text") 1 |_, args| {
        let text = text(&args[0], "fromisoformat()")?;
        let found = parse_datetime(&text)
            .or_else(|| parse_date(&text).map(|days| DateTime::naive(days * DAY)));
        datetime_value(found.ok_or_else(|| iso_error(Kind::DateTime, &text))?)
    };
    "fromtimestamp"("timestamp", "tz") 1 |_, args| {
        datetime_value(local_time(unix(&args[0])?, zone(args, 1)?))
    };
    "now"("tz") 0 |_, args| datetime_value(local_time(DateTime::now().local, zone(args, 0)?));
    "strptime"("text", "format") 2 |_, args| {
        let (text, format) = (text(&args[0], "strptime()")?, text(&args[1], "strptime()")?);
        let found = text::parse(&text, &format).map_err(value_error)?;
        datetime_value(found.ok_or_else(|| {
            let (text, format) = (
                crate::format::str_repr(&text),
                crate::format::str_repr(&format),
            );
            value_error(format!("time data {text} does not match format {format}"))
        })?)
    };
    "today"() 0 |_, _| datetime_value(local_time(DateTime::now().local, None));
    "utcfromtimestamp"("timestamp") 1 |_, _| Err(no_naive_utc("fromtimestamp(x, UTC)"));
    "utcnow"() 0 |_, _| Err(no_naive_utc("now(UTC)"));
};

/// The old functions return a time without a zone that looks like a local one.
fn no_naive_utc(instead: &str) -> Box<Raise> {
    raise(
        "AttributeError",
        format!("not supported, because the result has no time zone; use datetime.{instead}"),
    )
}

static DATE_STATIC: &[Native] = natives! {
    "fromisoformat"("text") 1 |_, args| {
        let text = text(&args[0], "fromisoformat()")?;
        date_value(parse_date(&text).ok_or_else(|| iso_error(Kind::Date, &text))?)
    };
    "fromordinal"("ordinal") 1 |_, args| {
        let ordinal = integer(&args[0], "fromordinal()")?;
        if !(1..=LAST_DAY + 1).contains(&ordinal) {
            return Err(value_error("ordinal must be in 1..3652059"));
        }
        date_value(ordinal - 1)
    };
    "fromtimestamp"("timestamp") 1 |_, args| {
        date_value(local_time(unix(&args[0])?, None).local.div_euclid(DAY))
    };
    "today"() 0 |_, _| date_value(local_time(DateTime::now().local, None).local.div_euclid(DAY));
};

static TIME_STATIC: &[Native] = natives! {
    "fromisoformat"("text") 1 |_, args| {
        let text = text(&args[0], "fromisoformat()")?;
        let micros = parse_time(&text).ok_or_else(|| iso_error(Kind::Time, &text))?;
        Ok(value(Moment::Time(micros)))
    };
};

fn format_method(args: &[Value]) -> Result {
    let Value::Moment(moment) = &args[0] else {
        return Err(wrong("datetime", &args[0]));
    };
    moment
        .format(&text(&args[1], "strftime()")?)
        .map(Value::str)
}

fn iso_calendar(args: &[Value]) -> Result {
    let parts: [i64; 3] = iso_week(this_day(args)?).into();
    Ok(Value::tuple(parts.map(Value::Int).to_vec()))
}

static DATETIME: &[Native] = natives! {
    "astimezone"("self", "tz") 1 |_, args| {
        let it = this_datetime(args)?;
        let utc = it.utc();
        let target = if let Some(zone) = zone(args, 1)? {
            zone
        } else {
            // The zone of this computer at that moment, as a constant offset.
            let system = system_zone();
            let local = system.localize(utc);
            let seconds = i32::try_from((local.local - utc) / SECOND).unwrap_or(0);
            let name = system.name_at(local.local, local.later);
            Zone::Fixed(seconds, Some(Arc::from(name)))
        };
        if it.zone.as_ref() == Some(&target) {
            return Ok(args[0].clone());
        }
        datetime_value(target.localize(utc))
    };
    "date"("self") 1 |_, args| date_value(this_day(args)?);
    "isocalendar"("self") 1 |_, args| iso_calendar(args);
    "isoformat"("self", "sep", "timespec") 1 |_, args| {
        let separator = given(args, 1).map(|value| text(value, "isoformat()")).transpose()?;
        let separator = separator.as_deref().map_or("T", |separator| separator);
        text::datetime(this_datetime(args)?, separator, &timespec(args, 2)?)
            .map(Value::str)
            .ok_or_else(unknown_timespec)
    };
    "isoweekday"("self") 1 |_, args| Ok(Value::Int(weekday(this_day(args)?) + 1));
    "replace"(
        "self", "year", "month", "day", "hour", "minute", "second", "microsecond", "tzinfo",
        "fold"
    ) 1 |_, args| {
        let it = this_datetime(args)?;
        let days = day_part(args, 1, civil_of(it.local.div_euclid(DAY)))?;
        datetime_value(DateTime {
            local: days * DAY + time_part(args, 4, it.local.rem_euclid(DAY))?,
            // `None` removes the zone.
            zone: if given(args, 8).is_some() {
                zone(args, 8)?
            } else {
                it.zone.clone()
            },
            later: fold(args, 9, it.later)?,
        })
    };
    "strftime"("self", "format") 2 |_, args| format_method(args);
    "time"("self") 1 |_, args| {
        Ok(value(Moment::Time(this_datetime(args)?.local.rem_euclid(DAY))))
    };
    "timestamp"("self") 1 |_, args| {
        let micros = this_datetime(args)?.utc() - UNIX_DAY * DAY;
        Ok(Value::Float(micros as f64 / 1e6))
    };
    "toordinal"("self") 1 |_, args| Ok(Value::Int(this_day(args)? + 1));
    "tzname"("self") 1 |_, args| {
        let it = this_datetime(args)?;
        let name = it.zone.as_ref().map(|zone| zone.name_at(it.local, it.later));
        Ok(name.map_or(Value::None, Value::str))
    };
    "utcoffset"("self") 1 |_, args| {
        let offset = this_datetime(args)?.offset();
        Ok(offset.map_or(Value::None, |seconds| value(Moment::Delta(seconds * SECOND))))
    };
    "weekday"("self") 1 |_, args| Ok(Value::Int(weekday(this_day(args)?)));
};

static DATE: &[Native] = natives! {
    "isocalendar"("self") 1 |_, args| iso_calendar(args);
    "isoformat"("self") 1 |_, args| Ok(Value::str(text::date(this_day(args)?)));
    "isoweekday"("self") 1 |_, args| Ok(Value::Int(weekday(this_day(args)?) + 1));
    "replace"("self", "year", "month", "day") 1 |_, args| {
        date_value(day_part(args, 1, civil_of(this_day(args)?))?)
    };
    "strftime"("self", "format") 2 |_, args| format_method(args);
    "toordinal"("self") 1 |_, args| Ok(Value::Int(this_day(args)? + 1));
    "weekday"("self") 1 |_, args| Ok(Value::Int(weekday(this_day(args)?)));
};

static TIME: &[Native] = natives! {
    "isoformat"("self", "timespec") 1 |_, args| {
        text::time(this_time(&args[0])?, &timespec(args, 1)?)
            .map(Value::str)
            .ok_or_else(unknown_timespec)
    };
    "replace"("self", "hour", "minute", "second", "microsecond") 1 |_, args| {
        let micros = time_part(args, 1, this_time(&args[0])?)?;
        Ok(value(Moment::Time(micros)))
    };
    "strftime"("self", "format") 2 |_, args| format_method(args);
};

static DELTA: &[Native] = natives! {
    "total_seconds"("self") 1 |_, args| {
        Ok(Value::Float(this_delta(&args[0])? as f64 / 1e6))
    };
};

#[cfg(test)]
mod tests {
    use rsl_types::{Type, native_fields, native_methods, native_statics};

    use super::*;

    #[test]
    fn the_checker_knows_every_name() {
        for kind in Kind::ALL {
            let ty = Type::Moment(kind);
            let names: Vec<&str> = methods(kind).iter().map(|native| native.name).collect();
            let known = native_methods(&ty).unwrap_or_default();
            let known: Vec<&str> = known.iter().map(|(name, _)| *name).collect();
            assert_eq!(names, known, "{kind}");
            for (name, _) in native_statics(&ty) {
                assert!(static_attribute(kind, name).is_some(), "{kind}.{name}");
            }
            let functions = [DATETIME_STATIC, DATE_STATIC, TIME_STATIC].concat_names(kind);
            for name in functions {
                let known = native_statics(&ty).iter().any(|(known, _)| *known == name);
                assert!(known, "{kind}.{name}");
            }
            let sample = match kind {
                Kind::DateTime => Moment::DateTime(DateTime::naive(0)),
                Kind::Date => Moment::Date(0),
                Kind::Time => Moment::Time(0),
                Kind::Delta => Moment::Delta(0),
                Kind::Zone => Moment::Zone(Zone::UTC),
                Kind::ZoneInfo => Moment::Zone(Zone::Region(TimeZone::UTC)),
            };
            for (name, _) in native_fields(kind) {
                assert!(field(&sample, name).is_some(), "{kind}.{name}");
            }
        }
    }

    trait Names {
        fn concat_names(&self, kind: Kind) -> Vec<&'static str>;
    }

    impl Names for [&'static [Native]; 3] {
        fn concat_names(&self, kind: Kind) -> Vec<&'static str> {
            let table = match kind {
                Kind::DateTime => self[0],
                Kind::Date => self[1],
                Kind::Time => self[2],
                _ => &[],
            };
            table.iter().map(|native| native.name).collect()
        }
    }
}
