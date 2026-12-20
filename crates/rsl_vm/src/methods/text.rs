//! Methods of `str`.

use std::rc::Rc;

use super::template;
use super::unicode;
use super::{spread, wrong_receiver};
use crate::builtins::{given, integer, natives, option, text};
use crate::error::{Raised, Result, raise, type_error, value_error};
use crate::interp::Vm;
use crate::value::{Native, Str, Value};

/// Widest padding, to keep the allocation small.
pub const MAX_WIDTH: usize = 1 << 24;

/// Methods of `str` that take any number of arguments, or keywords.
pub static SPREAD: &[Native] = &[spread("format", &["**"], |vm, args| {
    template::format(vm, args)
})];

/// Methods of `str` that do not need a receiver.
pub static STATIC: &[Native] = natives! {
    "maketrans"("x", "y", "z") 1 |_, args| maketrans(args);
};

/// Methods of `str`.
pub static METHODS: &[Native] = natives! {
    "capitalize"("self") 1 |_, args| Ok(Value::str(capitalize(this_str(args)?)));
    "casefold"("self") 1 |_, args| Ok(Value::str(map_chars(this_str(args)?, unicode::push_fold)));
    "center"("self", "width", "fillchar") 2 |_, args| pad(args, true, true);
    "count"("self", "sub", "start", "end") 2 |_, args| {
        let text = this_str(args)?;
        let part = text_arg(args, 1, "count()")?;
        let span = span(args, 2, text.char_count(), "count()")?;
        Ok(Value::len(count_in(text, &part, span)))
    };
    "encode"("self", "encoding", "errors") 1 |_, args| crate::bytes::encode_text(args);
    "endswith"("self", "suffix", "start", "end") 2 |_, args| {
        affix(args, "endswith()", |text, part| text.ends_with(part))
    };
    "expandtabs"("self", "tabsize") 1 |_, args| {
        let size = option(args, 1).map_or(Ok(8), width)?;
        Ok(Value::str(expand_tabs(this_str(args)?, size)))
    };
    "find"("self", "sub", "start", "end") 2 |_, args| {
        Ok(locate(args, false, "find()")?.map_or(Value::Int(-1), Value::len))
    };
    "format_map"("self", "mapping") 2 |vm, args| template::format_map(vm, &args[0], &args[1]);
    "index"("self", "sub", "start", "end") 2 |_, args| {
        locate(args, false, "index()")?
            .map(Value::len)
            .ok_or_else(|| value_error("substring not found"))
    };
    "isalnum"("self") 1 |_, args| {
        all_chars(args, |ch| unicode::is_alpha(ch) || unicode::is_numeric(ch))
    };
    "isalpha"("self") 1 |_, args| all_chars(args, unicode::is_alpha);
    "isascii"("self") 1 |_, args| Ok(Value::Bool(this_str(args)?.is_ascii()));
    "isdecimal"("self") 1 |_, args| all_chars(args, unicode::is_decimal);
    "isdigit"("self") 1 |_, args| all_chars(args, unicode::is_digit);
    "isidentifier"("self") 1 |_, args| {
        let mut chars = this_str(args)?.chars();
        let start = chars.next().is_some_and(unicode::is_identifier_start);
        Ok(Value::Bool(start && chars.all(unicode::is_identifier_part)))
    };
    "islower"("self") 1 |_, args| Ok(Value::Bool(is_cased_as(this_str(args)?, false)));
    "isnumeric"("self") 1 |_, args| all_chars(args, unicode::is_numeric);
    "isprintable"("self") 1 |_, args| {
        Ok(Value::Bool(this_str(args)?.chars().all(unicode::is_printable)))
    };
    "isspace"("self") 1 |_, args| all_chars(args, unicode::is_space);
    "istitle"("self") 1 |_, args| Ok(Value::Bool(is_title(this_str(args)?)));
    "isupper"("self") 1 |_, args| Ok(Value::Bool(is_cased_as(this_str(args)?, true)));
    "join"("self", "items") 2 join;
    "ljust"("self", "width", "fillchar") 2 |_, args| pad(args, false, true);
    "lower"("self") 1 |_, args| Ok(Value::str(this_str(args)?.to_lowercase()));
    "lstrip"("self", "chars") 1 |_, args| strip(args, true, false);
    "partition"("self", "sep") 2 |_, args| {
        let (text, separator) = (this_str(args)?, separator(&args[1])?);
        let parts = text
            .split_once(&**separator)
            .map_or([&***text, "", ""], |(before, after)| [before, &**separator, after]);
        Ok(Value::tuple(parts.map(Value::str).to_vec()))
    };
    "removeprefix"("self", "prefix") 2 |_, args| {
        let (text, part) = (this_str(args)?, text(&args[1], "removeprefix()")?);
        Ok(Value::str(text.strip_prefix(&**part).unwrap_or(text)))
    };
    "removesuffix"("self", "suffix") 2 |_, args| {
        let (text, part) = (this_str(args)?, text(&args[1], "removesuffix()")?);
        Ok(Value::str(text.strip_suffix(&**part).unwrap_or(text)))
    };
    "replace"("self", "old", "new", "count") 3 |_, args| {
        let (text, old, new) = (
            this_str(args)?,
            text(&args[1], "replace()")?,
            text(&args[2], "replace()")?,
        );
        let count = given(args, 3).map_or(Ok(-1), |count| integer(count, "replace()"))?;
        Ok(Value::str(match usize::try_from(count) {
            Ok(count) => text.replacen(&**old, &new, count),
            Err(_) => text.replace(&**old, &new),
        }))
    };
    "rfind"("self", "sub", "start", "end") 2 |_, args| {
        Ok(locate(args, true, "rfind()")?.map_or(Value::Int(-1), Value::len))
    };
    "rindex"("self", "sub", "start", "end") 2 |_, args| {
        locate(args, true, "rindex()")?
            .map(Value::len)
            .ok_or_else(|| value_error("substring not found"))
    };
    "rjust"("self", "width", "fillchar") 2 |_, args| pad(args, true, false);
    "rpartition"("self", "sep") 2 |_, args| {
        let (text, separator) = (this_str(args)?, separator(&args[1])?);
        let parts: [&str; 3] = match text.rsplit_once(&**separator) {
            Some((before, after)) => [before, &**separator, after],
            None => ["", "", &***text],
        };
        Ok(Value::tuple(parts.map(Value::str).to_vec()))
    };
    "rsplit"("self", "sep", "maxsplit") 1 |_, args| split(args, true);
    "rstrip"("self", "chars") 1 |_, args| strip(args, false, true);
    "split"("self", "sep", "maxsplit") 1 |_, args| split(args, false);
    "splitlines"("self", "keepends") 1 |vm, args| {
        let keep = match given(args, 1) {
            Some(keep) => vm.truthy(keep)?,
            None => false,
        };
        Ok(Value::list(split_lines(this_str(args)?, keep).into_iter().map(Value::str).collect()))
    };
    "startswith"("self", "prefix", "start", "end") 2 |_, args| {
        affix(args, "startswith()", |text, part| text.starts_with(part))
    };
    "strip"("self", "chars") 1 |_, args| strip(args, true, true);
    "swapcase"("self") 1 |_, args| Ok(Value::str(swapcase(this_str(args)?)));
    "title"("self") 1 |_, args| Ok(Value::str(title(this_str(args)?)));
    "translate"("self", "table") 2 |vm, args| translate(vm, this_str(args)?, &args[1]);
    "upper"("self") 1 |_, args| Ok(Value::str(this_str(args)?.to_uppercase()));
    "zfill"("self", "width") 2 |_, args| {
        let text = this_str(args)?;
        let missing = width(&args[1])?.saturating_sub(text.char_count());
        let (sign, digits) = if text.starts_with(['+', '-']) {
            text.split_at(1)
        } else {
            ("", &***text)
        };
        Ok(Value::str(format!("{sign}{}{digits}", "0".repeat(missing))))
    };
};

/// Reads the receiver.
fn this_str(args: &[Value]) -> Result<&Rc<Str>> {
    match &args[0] {
        Value::Str(text) => Ok(text),
        other => Err(wrong_receiver("str", other)),
    }
}

/// Reads a string argument that is not the receiver.
fn text_arg(args: &[Value], index: usize, what: &str) -> Result<Rc<Str>> {
    text(&args[index], what)
}

/// Reads the `start` and `end` arguments at `index` as `CPython` does, and returns them as
/// character offsets. Negative values count from the end, and `end` stops at `length`. A start
/// past `length` is kept, so that callers can tell it apart.
pub fn span(args: &[Value], index: usize, length: usize, what: &str) -> Result<(usize, usize)> {
    let limit = i64::try_from(length).unwrap_or(i64::MAX);
    let from_end = |value: i64| {
        if value < 0 {
            value.saturating_add(limit).max(0)
        } else {
            value
        }
    };
    let start = match option(args, index) {
        Some(start) => from_end(integer(start, what)?),
        None => 0,
    };
    let end = match option(args, index + 1) {
        Some(end) => from_end(integer(end, what)?).min(limit),
        None => limit,
    };
    let start = usize::try_from(start).unwrap_or(usize::MAX);
    let end = usize::try_from(end).unwrap_or(0);
    Ok((start, end))
}

/// Returns the characters of a span, or `None` when the span starts past the text or is empty
/// in the wrong order.
fn sub_text(text: &Str, (start, end): (usize, usize)) -> Option<&str> {
    if start > end || start > text.char_count() {
        return None;
    }
    if text.is_ascii() {
        return Some(&text[start..end]);
    }
    let from = text
        .char_indices()
        .nth(start)
        .map_or(text.len(), |(offset, _)| offset);
    let to = text[from..]
        .char_indices()
        .nth(end - start)
        .map_or(text.len(), |(offset, _)| from + offset);
    Some(&text[from..to])
}

/// Counts the non-overlapping occurrences of a part, as `str.count` does.
fn count_in(text: &Str, part: &str, span: (usize, usize)) -> usize {
    match sub_text(text, span) {
        None => 0,
        Some(hay) if part.is_empty() => hay.chars().count() + 1,
        Some(hay) => hay.matches(part).count(),
    }
}

/// Finds a part and returns its position in characters.
fn locate(args: &[Value], reverse: bool, what: &str) -> Result<Option<usize>> {
    let text = this_str(args)?;
    let part = text_arg(args, 1, what)?;
    let span = span(args, 2, text.char_count(), what)?;
    let Some(hay) = sub_text(text, span) else {
        return Ok(None);
    };
    let found = if reverse {
        hay.rfind(&**part)
    } else {
        hay.find(&**part)
    };
    Ok(found.map(|offset| {
        let before = if text.is_ascii() {
            offset
        } else {
            hay[..offset].chars().count()
        };
        span.0 + before
    }))
}

fn affix(args: &[Value], what: &str, test: fn(&str, &str) -> bool) -> Result {
    let value = this_str(args)?;
    let hay = sub_text(value, span(args, 2, value.char_count(), what)?);
    let check = |part: &str| hay.is_some_and(|hay| test(hay, part));
    if let Value::Tuple(parts) = &args[1] {
        for part in parts.iter() {
            if check(&text(part, what)?) {
                return Ok(Value::Bool(true));
            }
        }
        return Ok(Value::Bool(false));
    }
    Ok(Value::Bool(check(&text(&args[1], what)?)))
}

fn all_chars(args: &[Value], test: fn(char) -> bool) -> Result {
    let text = this_str(args)?;
    Ok(Value::Bool(!text.is_empty() && text.chars().all(test)))
}

/// Implements `isupper` and `islower`: some letter has the case and none has the other one.
fn is_cased_as(text: &str, upper: bool) -> bool {
    let mut cased = false;
    for ch in text.chars() {
        if unicode::is_titlecase(ch) {
            return false;
        }
        let other = if upper {
            ch.is_lowercase()
        } else {
            ch.is_uppercase()
        };
        if other {
            return false;
        }
        cased |= if upper {
            ch.is_uppercase()
        } else {
            ch.is_lowercase()
        };
    }
    cased
}

/// Implements `istitle`: every word starts with an uppercase letter and goes on in lowercase.
fn is_title(text: &str) -> bool {
    let mut cased = false;
    let mut previous = false;
    for ch in text.chars() {
        if ch.is_uppercase() || unicode::is_titlecase(ch) {
            if previous {
                return false;
            }
            previous = true;
            cased = true;
        } else if ch.is_lowercase() {
            if !previous {
                return false;
            }
            previous = true;
            cased = true;
        } else {
            previous = false;
        }
    }
    cased
}

fn map_chars(text: &str, push: fn(&mut String, char)) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        push(&mut out, ch);
    }
    out
}

fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    // Lowercasing the whole text keeps the final sigma rule, which looks at the first letter.
    let lowered = text.to_lowercase();
    let mut out = String::with_capacity(text.len());
    unicode::push_title(&mut out, first);
    let first_lower: usize = first.to_lowercase().map(char::len_utf8).sum();
    out.push_str(lowered.get(first_lower..).unwrap_or_default());
    out
}

fn title(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut previous_cased = false;
    for ch in text.chars() {
        if previous_cased {
            unicode::push_lower(&mut out, ch);
        } else {
            unicode::push_title(&mut out, ch);
        }
        previous_cased = unicode::is_cased(ch);
    }
    out
}

fn swapcase(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch.is_lowercase() {
            unicode::push_upper(&mut out, ch);
        } else if ch.is_uppercase() {
            unicode::push_lower(&mut out, ch);
        } else {
            // Titlecase letters keep their form.
            out.push(ch);
        }
    }
    out
}

/// Replaces tabs with spaces up to the next multiple of `size`. Line ends start a new column.
fn expand_tabs(text: &str, size: usize) -> String {
    let mut out = String::with_capacity(text.len());
    let mut column = 0;
    for ch in text.chars() {
        match ch {
            '\t' => {
                if size > 0 {
                    let spaces = size - column % size;
                    out.extend(std::iter::repeat_n(' ', spaces));
                    column += spaces;
                }
            }
            '\n' | '\r' => {
                out.push(ch);
                column = 0;
            }
            _ => {
                out.push(ch);
                column += 1;
            }
        }
    }
    out
}

/// Splits text at line breaks as `str.splitlines` does.
pub fn split_lines(text: &str, keep: bool) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut start = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((index, ch)) = chars.next() {
        if !unicode::is_line_break(ch) {
            continue;
        }
        let mut end = index + ch.len_utf8();
        if ch == '\r'
            && let Some(&(_, '\n')) = chars.peek()
        {
            chars.next();
            end += 1;
        }
        lines.push(&text[start..if keep { end } else { index }]);
        start = end;
    }
    if start < text.len() {
        lines.push(&text[start..]);
    }
    lines
}

/// Implements `str.translate`. A table maps code points to text, a number, `None` to delete, or
/// a missing key to keep the character.
fn translate(vm: &mut Vm, text: &Str, table: &Value) -> Result {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        let key = Value::Int(i64::from(u32::from(ch)));
        let mapped = match table {
            Value::Dict(dict) => dict.borrow().get(&key)?.cloned(),
            table => match vm.index(table, &key) {
                Ok(value) => Some(value),
                Err(raised) if is_lookup_error(&raised.raised) => None,
                Err(raised) => return Err(raised),
            },
        };
        match mapped {
            None => out.push(ch),
            Some(Value::None) => {}
            Some(Value::Int(code)) => {
                let mapped = u32::try_from(code).ok().and_then(char::from_u32);
                out.push(
                    mapped.ok_or_else(|| {
                        value_error("character mapping must be in range(0x110000)")
                    })?,
                );
            }
            Some(Value::Str(replacement)) => out.push_str(&replacement),
            Some(_) => {
                return Err(type_error(
                    "character mapping must return integer, None or str",
                ));
            }
        }
    }
    Ok(Value::str(out))
}

fn is_lookup_error(raised: &Raised) -> bool {
    matches!(raised, Raised::Runtime { kind, .. } if matches!(*kind, "KeyError" | "IndexError" | "LookupError"))
}

/// Implements `str.maketrans` with one, two or three arguments.
fn maketrans(args: &[Value]) -> Result {
    let mut table = crate::dict::Dict::default();
    match (given(args, 1), given(args, 2)) {
        (None, _) => {
            let Value::Dict(source) = &args[0] else {
                return Err(type_error(
                    "if you give only one argument to maketrans it must be a dict",
                ));
            };
            for (key, value) in source.borrow().iter() {
                let key = match key {
                    Value::Str(key) if key.char_count() == 1 => {
                        Value::Int(i64::from(u32::from(key.chars().next().unwrap_or_default())))
                    }
                    Value::Str(_) => {
                        return Err(value_error(
                            "string keys in translate table must be of length 1",
                        ));
                    }
                    Value::Int(_) => key.clone(),
                    _ => {
                        return Err(type_error(
                            "keys in translate table must be strings or integers",
                        ));
                    }
                };
                table.insert(key, value.clone())?;
            }
        }
        (Some(replacement), removed) => {
            let from = text(&args[0], "maketrans() argument 1")?;
            let to = text(replacement, "maketrans() argument 2")?;
            if from.char_count() != to.char_count() {
                return Err(value_error(
                    "the first two maketrans arguments must have equal length",
                ));
            }
            for (source, target) in from.chars().zip(to.chars()) {
                table.insert(
                    Value::Int(i64::from(u32::from(source))),
                    Value::Int(i64::from(u32::from(target))),
                )?;
            }
            if let Some(removed) = removed {
                for ch in text(removed, "maketrans() argument 3")?.chars() {
                    table.insert(Value::Int(i64::from(u32::from(ch))), Value::None)?;
                }
            }
        }
    }
    Ok(Value::dict(table))
}

fn separator(value: &Value) -> Result<Rc<Str>> {
    let separator = text(value, "separator")?;
    if separator.is_empty() {
        return Err(value_error("empty separator"));
    }
    Ok(separator)
}

fn join(vm: &mut Vm, args: &[Value]) -> Result {
    let separator = this_str(args)?;
    match &args[1] {
        Value::List(items) => join_items(separator, &items.borrow()),
        Value::Tuple(items) => join_items(separator, items),
        items => join_items(separator, &vm.collect(items)?),
    }
}

fn join_items(separator: &str, items: &[Value]) -> Result {
    let mut length = separator.len() * items.len().saturating_sub(1);
    for (index, item) in items.iter().enumerate() {
        let Value::Str(item) = item else {
            return Err(type_error(format!(
                "sequence item {index}: expected str instance, {} found",
                item.type_name()
            )));
        };
        length += item.len();
    }
    let mut out = String::with_capacity(length);
    for (index, item) in items.iter().enumerate() {
        if index > 0 {
            out.push_str(separator);
        }
        if let Value::Str(item) = item {
            out.push_str(item);
        }
    }
    Ok(Value::str(out))
}

fn width(value: &Value) -> Result<usize> {
    let width = integer(value, "width")?;
    let width = usize::try_from(width.max(0)).unwrap_or(usize::MAX);
    if width > MAX_WIDTH {
        return Err(raise("OverflowError", "width is too large"));
    }
    Ok(width)
}

fn pad(args: &[Value], left: bool, right: bool) -> Result {
    let value = this_str(args)?;
    let fill = match given(args, 2) {
        Some(fill) => text(fill, "fillchar")?,
        None => Rc::new(Str::from(" ".to_string())),
    };
    if fill.char_count() != 1 {
        return Err(type_error(
            "The fill character must be exactly one character long",
        ));
    }
    let width = width(&args[1])?;
    let missing = width.saturating_sub(value.char_count());
    let before = match (left, right) {
        // Python puts the odd character on the left only when the width is odd too.
        (true, true) => missing / 2 + (missing & width & 1),
        (true, false) => missing,
        _ => 0,
    };
    Ok(Value::str(format!(
        "{}{}{}",
        fill.repeat(before),
        &***value,
        fill.repeat(missing - before)
    )))
}

fn strip(args: &[Value], start: bool, end: bool) -> Result {
    let value = this_str(args)?;
    let chars = option(args, 1)
        .map(|chars| text(chars, "strip()"))
        .transpose()?;
    let matches = |ch: char| {
        chars
            .as_ref()
            .map_or_else(|| unicode::is_space(ch), |chars| chars.contains(ch))
    };
    let mut out: &str = value;
    if start {
        out = out.trim_start_matches(matches);
    }
    if end {
        out = out.trim_end_matches(matches);
    }
    Ok(Value::str(out))
}

fn split(args: &[Value], from_end: bool) -> Result {
    let value = this_str(args)?;
    let limit = match option(args, 2).map(Value::number) {
        None => usize::MAX,
        Some(Some(crate::number::Number::Int(limit))) => {
            usize::try_from(limit).unwrap_or(usize::MAX)
        }
        Some(_) => return Err(type_error("split() limit must be an integer")),
    };
    let Some(wanted) = option(args, 1) else {
        return Ok(Value::list(
            split_whitespace(value, limit, from_end)
                .into_iter()
                .map(Value::str)
                .collect(),
        ));
    };
    let wanted = separator(wanted)?;
    let parts: Vec<Value> = if from_end {
        let mut parts: Vec<Value> = value
            .rsplitn(limit.saturating_add(1), &**wanted)
            .map(Value::str)
            .collect();
        parts.reverse();
        parts
    } else if let ([separator], usize::MAX) = (wanted.as_bytes(), limit) {
        split_at_byte(value, *separator)
    } else if let (Some(char), usize::MAX) = (single_char(&wanted), limit) {
        // Looking for one character is much faster than for a substring.
        value.split(char).map(Value::str).collect()
    } else {
        value
            .splitn(limit.saturating_add(1), &**wanted)
            .map(Value::str)
            .collect()
    };
    Ok(Value::list(parts))
}

/// Splits at an ASCII character. The parts are counted first, so the list never grows.
fn split_at_byte(text: &str, separator: u8) -> Vec<Value> {
    let count = text.bytes().filter(|byte| *byte == separator).count();
    let mut parts = Vec::with_capacity(count + 1);
    let mut start = 0;
    for (index, byte) in text.bytes().enumerate() {
        if byte == separator {
            parts.push(Value::str(&text[start..index]));
            start = index + 1;
        }
    }
    parts.push(Value::str(&text[start..]));
    parts
}

fn single_char(text: &str) -> Option<char> {
    let mut chars = text.chars();
    chars.next().filter(|_| chars.next().is_none())
}

/// Splits at runs of whitespace. A limit counts the splits, and the rest keeps its inner spaces.
fn split_whitespace(text: &str, limit: usize, from_end: bool) -> Vec<&str> {
    if limit == usize::MAX {
        return text
            .split(unicode::is_space)
            .filter(|part| !part.is_empty())
            .collect();
    }
    let mut parts = Vec::new();
    let mut rest = text;
    let mut splits = 0;
    loop {
        rest = if from_end {
            rest.trim_end_matches(unicode::is_space)
        } else {
            rest.trim_start_matches(unicode::is_space)
        };
        if rest.is_empty() {
            break;
        }
        if splits == limit {
            parts.push(rest);
            break;
        }
        splits += 1;
        if from_end {
            let start = rest.rfind(unicode::is_space).map_or(0, |offset| {
                offset + rest[offset..].chars().next().map_or(1, char::len_utf8)
            });
            parts.push(&rest[start..]);
            rest = &rest[..start];
        } else {
            let end = rest.find(unicode::is_space).unwrap_or(rest.len());
            parts.push(&rest[..end]);
            rest = &rest[end..];
        }
    }
    if from_end {
        parts.reverse();
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_end_at_every_break() {
        assert_eq!(
            split_lines("a\r\nb\rc\n\nd", false),
            ["a", "b", "c", "", "d"]
        );
        assert_eq!(split_lines("a\x0bb\u{2028}", true), ["a\x0b", "b\u{2028}"]);
        assert_eq!(split_lines("", false), [] as [&str; 0]);
    }

    #[test]
    fn spans_count_from_the_end() {
        let text = Str::from("héllo".to_string());
        assert_eq!(sub_text(&text, (1, 3)), Some("él"));
        assert_eq!(sub_text(&text, (6, 6)), None);
        assert_eq!(sub_text(&text, (5, 5)), Some(""));
        assert_eq!(count_in(&text, "", (2, 1)), 0);
    }
}
