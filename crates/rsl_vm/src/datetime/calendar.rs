//! Calendar arithmetic: days, time zones, and lengths of time.

use std::cmp::Ordering;
use std::fmt;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use jiff::Timestamp;
use jiff::civil;
use jiff::tz::{AmbiguousOffset, TimeZone};

/// Microseconds of a second.
pub const SECOND: i64 = 1_000_000;
/// Microseconds of a day.
pub const DAY: i64 = 86_400 * SECOND;
/// Days from 0001-01-01 to 1970-01-01.
pub const UNIX_DAY: i64 = 719_162;
/// Day number of 9999-12-31.
pub const LAST_DAY: i64 = 3_652_058;

/// Number of the day, counted from 0001-01-01. The date must exist.
pub const fn days_of(year: i64, month: i64, day: i64) -> i64 {
    // Years start in March here, so a leap day comes last.
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let shifted = (month + 9) % 12;
    let day_of_year = (153 * shifted + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 306
}

/// Year, month, and day of a day number.
pub const fn civil_of(days: i64) -> (i64, i64, i64) {
    let days = days + 306;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted + 2) / 5 + 1;
    let month = (shifted + 2) % 12 + 1;
    (year_of_era + era * 400 + (month <= 2) as i64, month, day)
}

/// Number of days in a month.
pub const fn month_days(year: i64, month: i64) -> i64 {
    match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Day number of a date, unless the date does not exist.
pub fn checked_days(year: i64, month: i64, day: i64) -> Result<i64, &'static str> {
    if !(1..=9999).contains(&year) {
        return Err("year must be in 1..9999");
    }
    if !(1..=12).contains(&month) {
        return Err("month must be in 1..12");
    }
    if !(1..=month_days(year, month)).contains(&day) {
        return Err("day is out of range for month");
    }
    Ok(days_of(year, month, day))
}

/// Day of the week, 0 for Monday.
pub const fn weekday(days: i64) -> i64 {
    days.rem_euclid(7)
}

/// Number of the day in its year, 1 for the first of January.
pub const fn day_of_year(days: i64) -> i64 {
    days - days_of(civil_of(days).0, 1, 1) + 1
}

/// ISO year, week, and weekday.
pub const fn iso_week(days: i64) -> (i64, i64, i64) {
    // A week belongs to the year of its Thursday.
    let thursday = days - weekday(days) + 3;
    let year = civil_of(thursday).0;
    let week = (thursday - days_of(year, 1, 1)) / 7 + 1;
    (year, week, weekday(days) + 1)
}

/// Time zone.
#[derive(Clone, Debug)]
pub enum Zone {
    /// Constant offset in seconds, with a name when the program gave one.
    Fixed(i32, Option<Arc<str>>),
    /// Zone whose rules change the offset.
    Region(TimeZone),
}

impl PartialEq for Zone {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Fixed(a, _), Self::Fixed(b, _)) => a == b,
            (Self::Region(a), Self::Region(b)) => a == b,
            _ => false,
        }
    }
}

impl Zone {
    /// UTC.
    pub const UTC: Self = Self::Fixed(0, None);

    /// Offset from UTC in seconds at a local time.
    pub fn offset(&self, local: i64, later: bool) -> i64 {
        match self {
            Self::Fixed(seconds, _) => i64::from(*seconds),
            Self::Region(zone) => {
                let offset = match zone.to_ambiguous_timestamp(to_civil(local)).offset() {
                    AmbiguousOffset::Unambiguous { offset } => offset,
                    AmbiguousOffset::Gap { before, after }
                    | AmbiguousOffset::Fold { before, after } => {
                        if later {
                            after
                        } else {
                            before
                        }
                    }
                };
                offset.seconds().into()
            }
        }
    }

    /// Moves a time in UTC to this zone.
    pub fn localize(&self, utc: i64) -> DateTime {
        let (local, later) = match self {
            Self::Fixed(seconds, _) => (utc + i64::from(*seconds) * SECOND, false),
            Self::Region(zone) => {
                let offset = zone.to_offset(to_timestamp(utc));
                let local = utc + i64::from(offset.seconds()) * SECOND;
                let found = zone.to_ambiguous_timestamp(to_civil(local)).offset();
                let later = matches!(found, AmbiguousOffset::Fold { after, .. } if after == offset);
                (local, later)
            }
        };
        DateTime {
            local,
            zone: Some(self.clone()),
            later,
        }
    }

    /// Name of the zone at a local time, such as `CET`.
    pub fn name_at(&self, local: i64, later: bool) -> String {
        match self {
            Self::Fixed(..) => self.to_string(),
            Self::Region(zone) => {
                let utc = local - self.offset(local, later) * SECOND;
                let info = zone.to_offset_info(to_timestamp(utc));
                info.abbreviation().to_string()
            }
        }
    }
}

impl fmt::Display for Zone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Fixed(_, Some(name)) => f.write_str(name),
            Self::Fixed(0, None) => f.write_str("UTC"),
            Self::Fixed(seconds, None) => {
                write!(f, "UTC{}", super::text::offset((*seconds).into(), ":"))
            }
            Self::Region(zone) => f.write_str(zone.iana_name().unwrap_or("local")),
        }
    }
}

/// Date and time.
#[derive(Clone, Debug)]
pub struct DateTime {
    /// Microseconds since 0001-01-01 on the clock of the zone.
    pub local: i64,
    /// Time zone.
    pub zone: Option<Zone>,
    /// The second of two equal times, when clocks go back.
    pub later: bool,
}

impl DateTime {
    /// Date and time without a zone.
    pub const fn naive(local: i64) -> Self {
        Self {
            local,
            zone: None,
            later: false,
        }
    }

    /// Current time in UTC.
    pub fn now() -> Self {
        let since = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let micros = i64::try_from(since.as_micros()).unwrap_or(0);
        Zone::UTC.localize(micros + UNIX_DAY * DAY)
    }

    /// Returns whether both the date and, in UTC, the moment lie in the years 1 to 9999.
    pub const fn in_range(local: i64) -> bool {
        local >= 0 && local < (LAST_DAY + 1) * DAY
    }

    /// Offset from UTC in seconds.
    pub fn offset(&self) -> Option<i64> {
        let zone = self.zone.as_ref()?;
        Some(zone.offset(self.local, self.later))
    }

    /// Microseconds since 0001-01-01 in UTC. Without a zone the time belongs to this computer.
    pub fn utc(&self) -> i64 {
        let offset = self
            .offset()
            .unwrap_or_else(|| Zone::Region(TimeZone::system()).offset(self.local, self.later));
        self.local - offset * SECOND
    }

    /// Compares two times, or returns `None` when only one has a zone.
    pub fn order(&self, other: &Self) -> Option<Ordering> {
        Some(self.since(other)?.cmp(&0))
    }

    /// Returns whether two times are equal.
    ///
    /// A time that a clock shows twice, or skips, equals only times of its own zone. Within the
    /// zone both readings are equal, so they could not also equal two moments of another one.
    pub fn same(&self, other: &Self) -> bool {
        let unclear = |it: &Self| {
            let zone = it.zone.as_ref();
            zone.is_some_and(|zone| zone.offset(it.local, false) != zone.offset(it.local, true))
        };
        self.order(other) == Some(Ordering::Equal)
            && (self.zone == other.zone || !unclear(self) && !unclear(other))
    }

    /// Microseconds from `other` to this time. Clocks of the same zone are compared directly.
    pub fn since(&self, other: &Self) -> Option<i64> {
        if self.zone.is_some() != other.zone.is_some() {
            return None;
        }
        Some(if self.zone == other.zone {
            self.local - other.local
        } else {
            self.utc() - other.utc()
        })
    }
}

fn to_civil(local: i64) -> civil::DateTime {
    let (year, month, day) = civil_of(local.div_euclid(DAY));
    let micros = local.rem_euclid(DAY);
    let seconds = micros / SECOND;
    civil::DateTime::new(
        year as i16,
        month as i8,
        day as i8,
        (seconds / 3600) as i8,
        (seconds / 60 % 60) as i8,
        (seconds % 60) as i8,
        (micros % SECOND * 1000) as i32,
    )
    .unwrap_or_default()
}

fn to_timestamp(utc: i64) -> Timestamp {
    let limit = if utc > 0 {
        Timestamp::MAX
    } else {
        Timestamp::MIN
    };
    Timestamp::from_microsecond(utc - UNIX_DAY * DAY).unwrap_or(limit)
}

/// Divides and rounds to the nearest integer, to the even one in the middle.
pub fn divide(value: i128, by: i128) -> i128 {
    let (value, by) = if by < 0 { (-value, -by) } else { (value, by) };
    let (quotient, rest) = (value.div_euclid(by), value.rem_euclid(by));
    match rest.cmp(&(by - rest)) {
        Ordering::Less => quotient,
        Ordering::Equal => quotient + (quotient & 1),
        Ordering::Greater => quotient + 1,
    }
}

/// Multiplies (or divides) by a float without losing digits, and rounds once at the end.
pub fn scale(value: i64, by: f64, inverse: bool) -> Option<i64> {
    if !by.is_finite() {
        return None;
    }
    let bits = by.to_bits();
    let exponent = (bits >> 52 & 0x7ff) as i32;
    let fraction = i128::from(bits & ((1 << 52) - 1));
    let (mantissa, exponent) = if exponent == 0 {
        (fraction, -1074)
    } else {
        (fraction | 1 << 52, exponent - 1075)
    };
    let mantissa = if by < 0.0 { -mantissa } else { mantissa };
    // Dropping zeros keeps the numbers small, so `1.5` is `3 / 2`.
    let zeros = mantissa.trailing_zeros().min(52);
    let (mantissa, exponent) = (mantissa >> zeros, exponent + zeros as i32);
    let power = |exponent: i32| {
        1_i128
            .checked_shl(exponent.unsigned_abs())
            .filter(|it| *it > 0)
    };
    let value = i128::from(value);
    let exact = power(exponent).and_then(|power| {
        let (top, bottom) = match (inverse, exponent > 0) {
            (false, true) => (value.checked_mul(mantissa)?.checked_mul(power)?, 1),
            (false, false) => (value.checked_mul(mantissa)?, power),
            (true, true) => (value, mantissa.checked_mul(power)?),
            (true, false) => (value.checked_mul(power)?, mantissa),
        };
        Some(divide(top, bottom))
    });
    let result = exact.or_else(|| {
        let result = if inverse {
            value as f64 / by
        } else {
            value as f64 * by
        };
        (result.abs() < 9e18).then(|| result.round_ties_even() as i128)
    });
    i64::try_from(result?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_every_day() {
        let mut expected = (1, 1, 1);
        for days in 0..=LAST_DAY {
            let (year, month, day) = civil_of(days);
            assert_eq!((year, month, day), expected);
            assert_eq!(days_of(year, month, day), days);
            expected = if day < month_days(year, month) {
                (year, month, day + 1)
            } else if month < 12 {
                (year, month + 1, 1)
            } else {
                (year + 1, 1, 1)
            };
        }
        assert_eq!(expected, (10_000, 1, 1));
        assert_eq!(days_of(1970, 1, 1), UNIX_DAY);
    }

    #[test]
    fn rounds_to_even() {
        for (value, by, result) in [(5, 2, 2), (7, 2, 4), (-5, 2, -2), (5, -2, -2), (8, 3, 3)] {
            assert_eq!(divide(value, by), result, "{value} / {by}");
        }
        assert_eq!(scale(3, 0.5, false), Some(2));
        assert_eq!(scale(10, 4.0, true), Some(2));
        assert_eq!(scale(i64::MAX, 1.0, false), Some(i64::MAX));
        assert_eq!(scale(i64::MAX, 2.0, false), None);
        assert_eq!(scale(1, f64::NAN, false), None);
    }
}
