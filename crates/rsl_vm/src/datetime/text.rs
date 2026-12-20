//! Text of dates and times: ISO 8601, `strftime`, and `strptime`.

use std::fmt::Write as _;

use crate::datetime::calendar::{
    DAY, DateTime, SECOND, UNIX_DAY, Zone, checked_days, civil_of, day_of_year, days_of, iso_week,
    month_days, weekday,
};

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

const WEEKDAYS: [&str; 7] = [
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
];

/// Writes `2024-05-01`.
pub fn date(days: i64) -> String {
    let (year, month, day) = civil_of(days);
    format!("{year:04}-{month:02}-{day:02}")
}

/// Writes a time of the day with the precision that `timespec` names.
pub fn time(micros: i64, timespec: &str) -> Option<String> {
    let seconds = micros / SECOND;
    let (hour, minute, second) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    let rest = micros % SECOND;
    Some(match timespec {
        "auto" if rest == 0 => format!("{hour:02}:{minute:02}:{second:02}"),
        "auto" | "microseconds" => format!("{hour:02}:{minute:02}:{second:02}.{rest:06}"),
        "milliseconds" => format!("{hour:02}:{minute:02}:{second:02}.{:03}", rest / 1000),
        "seconds" => format!("{hour:02}:{minute:02}:{second:02}"),
        "minutes" => format!("{hour:02}:{minute:02}"),
        "hours" => format!("{hour:02}"),
        _ => return None,
    })
}

/// Writes an offset such as `+03:00`.
pub fn offset(seconds: i64, colon: &str) -> String {
    let sign = if seconds < 0 { '-' } else { '+' };
    let seconds = seconds.abs();
    let mut out = format!("{sign}{:02}{colon}{:02}", seconds / 3600, seconds / 60 % 60);
    if seconds % 60 != 0 {
        let _ = write!(out, "{colon}{:02}", seconds % 60);
    }
    out
}

/// Writes `2024-05-01T12:30:00+00:00`.
pub fn datetime(moment: &DateTime, separator: &str, timespec: &str) -> Option<String> {
    let time = time(moment.local.rem_euclid(DAY), timespec)?;
    let zone = moment.offset().map(|seconds| offset(seconds, ":"));
    Some(format!(
        "{}{separator}{time}{}",
        date(moment.local.div_euclid(DAY)),
        zone.unwrap_or_default()
    ))
}

/// Writes a length of time as Python does: `1 day, 2:03:04`.
pub fn delta(micros: i64) -> String {
    let (days, rest) = (micros.div_euclid(DAY), micros.rem_euclid(DAY));
    let mut out = match days {
        0 => String::new(),
        1 | -1 => format!("{days} day, "),
        _ => format!("{days} days, "),
    };
    let time = time(rest, "auto").unwrap_or_default();
    out.push_str(time.strip_prefix('0').unwrap_or(&time));
    out
}

// Reading ISO 8601 ------------------------------------------------------------------------------

/// Reads a number of exactly `length` digits from the front.
fn digits(text: &mut &str, length: usize) -> Option<i64> {
    let (head, rest) = text.split_at_checked(length)?;
    if !head.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    *text = rest;
    head.parse().ok()
}

fn eat(text: &mut &str, prefix: char) -> bool {
    let rest = text.strip_prefix(prefix);
    *text = rest.unwrap_or(text);
    rest.is_some()
}

/// Reads `2024-05-01` or `20240501`.
pub fn parse_date(text: &str) -> Option<i64> {
    let mut rest = text;
    let days = take_date(&mut rest)?;
    rest.is_empty().then_some(days)
}

fn take_date(rest: &mut &str) -> Option<i64> {
    let year = digits(rest, 4)?;
    let dashes = eat(rest, '-');
    let month = digits(rest, 2)?;
    if dashes && !eat(rest, '-') {
        return None;
    }
    checked_days(year, month, digits(rest, 2)?).ok()
}

/// Reads hours, and optionally minutes, seconds, and their fraction.
fn take_time(rest: &mut &str) -> Option<i64> {
    let hour = digits(rest, 2)?;
    let colons = rest.starts_with(':');
    let mut parts = [0, 0];
    for part in &mut parts {
        let more = if colons {
            eat(rest, ':')
        } else {
            rest.starts_with(|ch: char| ch.is_ascii_digit())
        };
        if !more {
            break;
        }
        *part = digits(rest, 2)?;
    }
    let mut micros = 0;
    if rest.starts_with(['.', ',']) {
        let fraction = &rest[1..];
        let end = fraction
            .find(|ch: char| !ch.is_ascii_digit())
            .unwrap_or(fraction.len());
        if end == 0 {
            return None;
        }
        // More digits than the language keeps are dropped.
        micros = format!("{:0<6.6}", &fraction[..end]).parse().ok()?;
        *rest = &fraction[end..];
    }
    let [minute, second] = parts;
    (hour < 24 && minute < 60 && second < 60)
        .then_some(((hour * 60 + minute) * 60 + second) * SECOND + micros)
}

/// Reads a time of the day without a zone.
pub fn parse_time(text: &str) -> Option<i64> {
    let mut rest = text.strip_prefix('T').unwrap_or(text);
    let micros = take_time(&mut rest)?;
    rest.is_empty().then_some(micros)
}

/// Reads `Z`, `+03:00`, or `+0300`.
fn parse_zone(text: &str) -> Option<Zone> {
    if text == "Z" {
        return Some(Zone::UTC);
    }
    let negative = text.starts_with('-');
    let mut rest = text.strip_prefix(['+', '-'])?;
    let micros = take_time(&mut rest)?;
    if !rest.is_empty() || micros % SECOND != 0 {
        return None;
    }
    let seconds = i32::try_from(micros / SECOND).ok()?;
    Some(Zone::Fixed(if negative { -seconds } else { seconds }, None))
}

/// Reads a date with a time, such as `2024-05-01T12:30:00Z`.
pub fn parse_datetime(text: &str) -> Option<DateTime> {
    let mut rest = text;
    let days = take_date(&mut rest)?;
    // Any single character separates the date and the time.
    let mut chars = rest.chars();
    chars.next()?;
    rest = chars.as_str();
    let micros = take_time(&mut rest)?;
    let zone = if rest.is_empty() {
        None
    } else {
        Some(parse_zone(rest)?)
    };
    Some(DateTime {
        local: days * DAY + micros,
        zone,
        later: false,
    })
}

// Formats ---------------------------------------------------------------------------------------

/// Writes a moment in a format such as `%d.%m.%Y`, or names the unknown directive.
pub fn format(moment: &DateTime, format: &str) -> Result<String, String> {
    let days = moment.local.div_euclid(DAY);
    let micros = moment.local.rem_euclid(DAY);
    let (year, month, day) = civil_of(days);
    let seconds = micros / SECOND;
    let (hour, minute, second) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    let half = (hour + 11) % 12 + 1;
    let month_name = MONTHS[usize::try_from(month - 1).unwrap_or(0)];
    let week_day = weekday(days);
    let day_name = WEEKDAYS[usize::try_from(week_day).unwrap_or(0)];
    let year_day = day_of_year(days);
    let mut out = String::with_capacity(format.len() * 2);
    let mut chars = format.chars();
    while let Some(ch) = chars.next() {
        if ch != '%' {
            out.push(ch);
            continue;
        }
        let directive = chars.next();
        let nested = |part| self::format(moment, part);
        let written = match directive {
            Some('Y') => write!(out, "{year:04}"),
            Some('m') => write!(out, "{month:02}"),
            Some('d') => write!(out, "{day:02}"),
            Some('e') => write!(out, "{day:2}"),
            Some('H') => write!(out, "{hour:02}"),
            Some('I') => write!(out, "{half:02}"),
            Some('M') => write!(out, "{minute:02}"),
            Some('S') => write!(out, "{second:02}"),
            Some('f') => write!(out, "{:06}", micros % SECOND),
            Some('p') => write!(out, "{}", if hour < 12 { "AM" } else { "PM" }),
            Some('y') => write!(out, "{:02}", year % 100),
            Some('B') => write!(out, "{month_name}"),
            Some('b') => write!(out, "{}", &month_name[..3]),
            Some('A') => write!(out, "{day_name}"),
            Some('a') => write!(out, "{}", &day_name[..3]),
            Some('j') => write!(out, "{year_day:03}"),
            Some('w') => write!(out, "{}", (week_day + 1) % 7),
            Some('u') => write!(out, "{}", week_day + 1),
            Some('U') => write!(out, "{:02}", (year_day + 6 - (week_day + 1) % 7) / 7),
            Some('W') => write!(out, "{:02}", (year_day + 6 - week_day) / 7),
            Some('G') => write!(out, "{:04}", iso_week(days).0),
            Some('V') => write!(out, "{:02}", iso_week(days).1),
            Some('z') => {
                let zone = moment.offset().map(|seconds| offset(seconds, ""));
                write!(out, "{}", zone.unwrap_or_default())
            }
            Some('Z') => {
                let zone = moment.zone.as_ref();
                let name = zone.map(|zone| zone.name_at(moment.local, moment.later));
                write!(out, "{}", name.unwrap_or_default())
            }
            Some('s') => write!(
                out,
                "{}",
                moment.utc().div_euclid(SECOND) - UNIX_DAY * 86_400
            ),
            Some('c') => write!(out, "{}", nested("%a %b %e %H:%M:%S %Y")?),
            Some('D' | 'x') => write!(out, "{}", nested("%m/%d/%y")?),
            Some('F') => write!(out, "{}", nested("%Y-%m-%d")?),
            Some('T' | 'X') => write!(out, "{}", nested("%H:%M:%S")?),
            Some('R') => write!(out, "{}", nested("%H:%M")?),
            Some('%') => write!(out, "%"),
            other => {
                let other = other.map_or_else(String::new, String::from);
                return Err(format!("unknown directive `%{other}` in `{format}`"));
            }
        };
        // Writing into a string cannot fail.
        let _ = written;
    }
    Ok(out)
}

/// What `strptime` has read so far.
#[derive(Default)]
struct Parsed {
    year: Option<i64>,
    month: Option<i64>,
    day: Option<i64>,
    hour: i64,
    minute: i64,
    second: i64,
    micros: i64,
    afternoon: Option<bool>,
    day_of_year: Option<i64>,
    zone: Option<Zone>,
}

/// Reads up to `length` digits.
fn number(text: &mut &str, length: usize) -> Option<i64> {
    let count = text.bytes().take(length);
    let count = count.take_while(u8::is_ascii_digit).count();
    if count == 0 {
        return None;
    }
    digits(text, count)
}

/// Stores a part that was read, and returns whether there was one.
fn put(slot: &mut i64, value: Option<i64>) -> bool {
    *slot = value.unwrap_or(0);
    value.is_some()
}

/// Reads one of the names, whole or only its first three letters.
fn name(text: &mut &str, names: &[&str], short: bool) -> Option<i64> {
    let index = names.iter().position(|name| {
        let name = if short { &name[..3] } else { name };
        let head = text.get(..name.len());
        let found = head.is_some_and(|head| head.eq_ignore_ascii_case(name));
        if found {
            *text = &text[name.len()..];
        }
        found
    })?;
    i64::try_from(index).ok()
}

/// Reads a moment in a format. The outer error is about the format, the inner `None` about the
/// text.
pub fn parse(text: &str, format: &str) -> Result<Option<DateTime>, String> {
    let mut parsed = Parsed::default();
    let mut rest = text;
    let mut chars = format.chars();
    while let Some(ch) = chars.next() {
        let matched = if ch.is_whitespace() {
            let trimmed = rest.trim_start();
            let found = trimmed.len() < rest.len();
            rest = trimmed;
            found || rest.is_empty()
        } else if ch == '%' {
            match chars.next() {
                Some('%') => eat(&mut rest, '%'),
                Some(directive) => parsed
                    .read(&mut rest, directive)
                    .ok_or_else(|| format!("unknown directive `%{directive}` in `{format}`"))?,
                None => return Err(format!("stray `%` in `{format}`")),
            }
        } else {
            eat(&mut rest, ch)
        };
        if !matched {
            return Ok(None);
        }
    }
    Ok(rest.is_empty().then(|| parsed.finish()).flatten())
}

impl Parsed {
    /// Reads one directive. Returns `None` when it is unknown.
    fn read(&mut self, rest: &mut &str, directive: char) -> Option<bool> {
        Some(match directive {
            'H' => put(&mut self.hour, number(rest, 2)) && self.hour < 24,
            'I' => put(&mut self.hour, number(rest, 2)) && (1..=12).contains(&self.hour),
            'M' => put(&mut self.minute, number(rest, 2)) && self.minute < 60,
            'S' => put(&mut self.second, number(rest, 2)) && self.second < 60,
            'm' => {
                self.month = number(rest, 2);
                self.month.is_some()
            }
            'd' | 'e' => {
                self.day = number(rest, 2);
                self.day.is_some()
            }
            'j' => {
                self.day_of_year = number(rest, 3);
                self.day_of_year.is_some()
            }
            'Y' => {
                self.year = digits(rest, 4);
                self.year.is_some()
            }
            'y' => {
                let year = digits(rest, 2);
                // The rule of POSIX.
                self.year = year.map(|year| year + if year < 69 { 2000 } else { 1900 });
                year.is_some()
            }
            'f' => {
                let before = rest.len();
                let value = number(rest, 6);
                let length = u32::try_from(before - rest.len()).unwrap_or(0);
                self.micros = value.unwrap_or(0) * 10_i64.pow(6 - length);
                value.is_some()
            }
            'B' | 'b' => {
                self.month = name(rest, &MONTHS, directive == 'b').map(|index| index + 1);
                self.month.is_some()
            }
            'A' | 'a' => name(rest, &WEEKDAYS, directive == 'a').is_some(),
            'p' => {
                let half = name(rest, &["AM", "PM"], false);
                self.afternoon = half.map(|half| half == 1);
                half.is_some()
            }
            'z' => {
                let length = rest
                    .find(|ch: char| !ch.is_ascii_digit() && !matches!(ch, '+' | '-' | ':' | 'Z'))
                    .unwrap_or(rest.len());
                self.zone = parse_zone(&rest[..length]);
                *rest = &rest[length..];
                self.zone.is_some()
            }
            'Z' => {
                // Python accepts the name and forgets it. Here it is the zone it names.
                let known = name(rest, &["UTC", "GMT"], false).is_some();
                if known && self.zone.is_none() {
                    self.zone = Some(Zone::UTC);
                }
                known
            }
            'F' | 'T' | 'R' | 'D' => {
                let parts: &[(char, char)] = match directive {
                    'F' => &[('Y', '-'), ('m', '-'), ('d', ' ')],
                    'T' => &[('H', ':'), ('M', ':'), ('S', ' ')],
                    'R' => &[('H', ':'), ('M', ' ')],
                    _ => &[('m', '/'), ('d', '/'), ('y', ' ')],
                };
                parts.iter().all(|(directive, separator)| {
                    self.read(rest, *directive) == Some(true)
                        && (*separator == ' ' || eat(rest, *separator))
                })
            }
            _ => return None,
        })
    }

    fn finish(self) -> Option<DateTime> {
        let year = self.year.unwrap_or(1900);
        let days = match self.day_of_year {
            Some(day) if self.month.is_none() && self.day.is_none() => {
                let length = 337 + month_days(year, 2);
                if !(1..=9999).contains(&year) || !(1..=length).contains(&day) {
                    return None;
                }
                days_of(year, 1, 1) + day - 1
            }
            _ => checked_days(year, self.month.unwrap_or(1), self.day.unwrap_or(1)).ok()?,
        };
        let hour = match self.afternoon {
            Some(afternoon) => self.hour % 12 + if afternoon { 12 } else { 0 },
            None => self.hour,
        };
        let seconds = (hour * 60 + self.minute) * 60 + self.second;
        Some(DateTime {
            local: days * DAY + seconds * SECOND + self.micros,
            zone: self.zone,
            later: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round(text: &str) -> Option<String> {
        datetime(&parse_datetime(text)?, "T", "auto")
    }

    #[test]
    fn reads_what_it_writes() {
        for text in [
            "0001-01-01T00:00:00",
            "2024-02-29T23:59:59.000001",
            "2024-05-01T12:30:00+00:00",
            "9999-12-31T23:59:59.999999-03:30",
        ] {
            assert_eq!(round(text).as_deref(), Some(text));
        }
        let short = "2024-05-01T12:30:00+00:00";
        for text in [
            "2024-05-01 12:30Z",
            "20240501T1230Z",
            "2024-05-01T12:30:00.0000009Z",
        ] {
            assert_eq!(round(text).as_deref(), Some(short), "{text}");
        }
    }

    #[test]
    fn rejects_wrong_text() {
        for text in [
            "",
            "2024-05-01",
            "2024-05-01T",
            "2023-02-29T00:00",
            "2024-0501T00:00",
            "2024-05-01T24:00",
            "2024-05-01T12:30:00+24:00",
            "2024-05-01T12:30:00 UTC",
            "2024-05-01T12:30:00.Z",
            "2024-05-01T12:",
            "٢٠٢٤-05-01T12:30",
            "2024-05-01éé",
        ] {
            assert_eq!(round(text), None, "{text}");
        }
    }
}
