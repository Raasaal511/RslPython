//! Methods of `bytes` and the module `base64`.

use std::borrow::Cow;
use std::rc::Rc;

use ::bytes::Bytes;
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE};
use memchr::memmem;

use crate::builtins::{given, integer, natives, option, text};
use crate::error::{Raise, Result, raise, type_error, value_error};
use crate::interp::Vm;
use crate::methods::{MAX_WIDTH, span};
use crate::number::Number;
use crate::value::{Native, Value};

/// Largest result of `bytes(count)`.
const MAX_ZEROS: i64 = 1 << 30;

/// Writes `b'...'` as Python does.
pub fn repr(bytes: &[u8]) -> String {
    let quote = if bytes.contains(&b'\'') && !bytes.contains(&b'"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(bytes.len() + 3);
    out.push('b');
    out.push(quote);
    for byte in bytes {
        match byte {
            b'\\' => out.push_str("\\\\"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b'\t' => out.push_str("\\t"),
            0x20..0x7f => {
                if char::from(*byte) == quote {
                    out.push('\\');
                }
                out.push(char::from(*byte));
            }
            _ => out.push_str(&format!("\\x{byte:02x}")),
        }
    }
    out.push(quote);
    out
}

/// Creates a value.
pub fn value(bytes: impl Into<Bytes>) -> Value {
    Value::Bytes(Rc::new(bytes.into()))
}

/// Reads an argument that must be `bytes`.
pub fn bytes<'a>(value: &'a Value, what: &str) -> Result<&'a Rc<Bytes>> {
    match value {
        Value::Bytes(bytes) => Ok(bytes),
        other => Err(type_error(format!(
            "{what} expects bytes, found `{}`",
            other.type_name()
        ))),
    }
}

/// Reads bytes to look for: `bytes`, or one byte as a number.
fn pattern(value: &Value, what: &str) -> Result<Bytes> {
    match value {
        Value::Int(_) | Value::Bool(_) => Ok(Bytes::from(vec![byte(value)?])),
        value => bytes(value, what).map(|bytes| Bytes::clone(bytes)),
    }
}

fn byte(value: &Value) -> Result<u8> {
    u8::try_from(integer(value, "bytes")?)
        .map_err(|_| value_error("bytes must be in range(0, 256)"))
}

/// Implements `part in bytes`.
pub fn contains(bytes: &[u8], part: &Value) -> Result<bool> {
    Ok(memmem::find(bytes, &pattern(part, "`in <bytes>`")?).is_some())
}

/// Creates the value of `bytes(...)`.
pub fn construct(vm: &mut Vm, args: &[Value]) -> Result {
    let Some(source) = given(args, 0) else {
        return Ok(value(Bytes::new()));
    };
    if let Value::Str(source) = source {
        let Some(encoding) = given(args, 1) else {
            return Err(type_error(
                "bytes() of a string needs an encoding, use text.encode()",
            ));
        };
        return encode(source, &text(encoding, "bytes()")?, "strict");
    }
    if let Value::Bytes(_) = source {
        return Ok(source.clone());
    }
    if let Some(number) = source.number() {
        let Number::Int(count) = number else {
            return Err(type_error("bytes() expects an int"));
        };
        if !(0..=MAX_ZEROS).contains(&count) {
            return Err(value_error("bytes() count is negative or too large"));
        }
        return Ok(value(vec![0; usize::try_from(count).unwrap_or(0)]));
    }
    let items = vm.collect(source)?;
    let items: Result<Vec<u8>> = items.iter().map(byte).collect();
    items.map(value)
}

/// Encodings that are supported.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Encoding {
    Utf8,
    Ascii,
    Latin1,
}

impl Encoding {
    /// Looks an encoding up by its name.
    pub fn find(name: &str) -> Result<Self> {
        let plain = name.to_ascii_lowercase().replace('_', "-");
        match plain.as_str() {
            "utf-8" | "utf8" => Ok(Self::Utf8),
            "ascii" | "us-ascii" => Ok(Self::Ascii),
            "latin-1" | "latin1" | "iso-8859-1" => Ok(Self::Latin1),
            _ => Err(raise(
                "LookupError",
                format!("unknown encoding: {name}; use utf-8, ascii, or latin-1"),
            )),
        }
    }

    const fn name(self) -> &'static str {
        match self {
            Self::Utf8 => "utf-8",
            Self::Ascii => "ascii",
            Self::Latin1 => "latin-1",
        }
    }
}

/// What to do with parts that cannot be converted.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Errors {
    Strict,
    Ignore,
    Replace,
}

impl Errors {
    /// Looks an error handler up by its name.
    pub fn find(name: &str) -> Result<Self> {
        match name {
            "strict" => Ok(Self::Strict),
            "ignore" => Ok(Self::Ignore),
            "replace" => Ok(Self::Replace),
            _ => Err(raise(
                "LookupError",
                format!("unknown error handler name '{name}'"),
            )),
        }
    }
}

/// Converts text to bytes.
fn encode(source: &str, encoding: &str, errors: &str) -> Result {
    let (encoding, errors) = (Encoding::find(encoding)?, Errors::find(errors)?);
    encode_with(source, encoding, errors).map(|bytes| value(bytes.into_owned()))
}

/// Converts text to bytes with an encoding that was looked up already.
pub fn encode_with(source: &str, encoding: Encoding, errors: Errors) -> Result<Cow<'_, [u8]>> {
    let limit = match encoding {
        Encoding::Utf8 => return Ok(Cow::Borrowed(source.as_bytes())),
        Encoding::Ascii => 0x80,
        Encoding::Latin1 => 0x100,
    };
    let mut out = Vec::with_capacity(source.len());
    for (position, ch) in source.chars().enumerate() {
        match u8::try_from(ch) {
            Ok(byte) if u32::from(byte) < limit => out.push(byte),
            _ if errors == Errors::Ignore => {}
            _ if errors == Errors::Replace => out.push(b'?'),
            _ => {
                let name = encoding.name();
                let code = u32::from(ch);
                return Err(raise(
                    "UnicodeEncodeError",
                    format!(
                        "'{name}' codec can't encode character '{ch}' (U+{code:04X}) in position {position}: ordinal not in range({limit})"
                    ),
                ));
            }
        }
    }
    Ok(Cow::Owned(out))
}

/// Error about a byte that does not belong to UTF-8.
fn wrong_utf8(bytes: &[u8], error: std::str::Utf8Error) -> Box<Raise> {
    let position = error.valid_up_to();
    let byte = bytes.get(position).copied().unwrap_or(0);
    let reason = match error.error_len() {
        None => "unexpected end of data",
        Some(_) if matches!(byte, 0xc2..=0xf4) => "invalid continuation byte",
        Some(_) => "invalid start byte",
    };
    let length = error.error_len().unwrap_or(bytes.len() - position);
    let place = if length > 1 {
        let last = position + length - 1;
        format!("bytes in position {position}-{last}")
    } else {
        format!("byte 0x{byte:02x} in position {position}")
    };
    raise(
        "UnicodeDecodeError",
        format!("'utf-8' codec can't decode {place}: {reason}"),
    )
}

/// Reads bytes as UTF-8.
pub fn utf8(bytes: &[u8]) -> Result<&str> {
    std::str::from_utf8(bytes).map_err(|error| wrong_utf8(bytes, error))
}

/// Converts bytes to text.
fn decode(bytes: &[u8], encoding: &str, errors: &str) -> Result {
    let (encoding, errors) = (Encoding::find(encoding)?, Errors::find(errors)?);
    decode_with(bytes, encoding, errors).map(|text| Value::str(text.into_owned()))
}

/// Converts bytes to text with an encoding that was looked up already.
pub fn decode_with(bytes: &[u8], encoding: Encoding, errors: Errors) -> Result<Cow<'_, str>> {
    match (encoding, errors) {
        (Encoding::Utf8, Errors::Strict) => utf8(bytes).map(Cow::Borrowed),
        (Encoding::Utf8, _) => {
            let mut out = String::with_capacity(bytes.len());
            for chunk in bytes.utf8_chunks() {
                out.push_str(chunk.valid());
                if errors == Errors::Replace && !chunk.invalid().is_empty() {
                    out.push('\u{fffd}');
                }
            }
            Ok(Cow::Owned(out))
        }
        (Encoding::Latin1, _) => Ok(Cow::Owned(
            bytes.iter().copied().map(char::from).collect::<String>(),
        )),
        (Encoding::Ascii, _) => {
            let mut out = String::with_capacity(bytes.len());
            for (position, byte) in bytes.iter().enumerate() {
                match (byte, errors) {
                    (0..0x80, _) => out.push(char::from(*byte)),
                    (_, Errors::Ignore) => {}
                    (_, Errors::Replace) => out.push('\u{fffd}'),
                    (_, Errors::Strict) => {
                        return Err(raise(
                            "UnicodeDecodeError",
                            format!(
                                "'ascii' codec can't decode byte 0x{byte:02x} in position {position}: ordinal not in range(128)"
                            ),
                        ));
                    }
                }
            }
            Ok(Cow::Owned(out))
        }
    }
}

/// Reads the names of an encoding and of an error handler.
fn codec(args: &[Value]) -> Result<(String, String)> {
    let name = |index, default: &str| {
        given(args, index).map_or_else(
            || Ok(default.to_string()),
            |value| text(value, "encoding").map(|text| text.to_string()),
        )
    };
    Ok((name(1, "utf-8")?, name(2, "strict")?))
}

/// Implements `str.encode`.
pub fn encode_text(args: &[Value]) -> Result {
    let (encoding, errors) = codec(args)?;
    encode(&text(&args[0], "encode()")?, &encoding, &errors)
}

fn from_hex(source: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(source.len() / 2);
    for group in source.split_ascii_whitespace() {
        let (pairs, rest) = group.as_bytes().as_chunks::<2>();
        if !rest.is_empty() {
            return None;
        }
        for pair in pairs {
            let digit = |byte: u8| char::from(byte).to_digit(16);
            out.push(u8::try_from(digit(pair[0])? * 16 + digit(pair[1])?).ok()?);
        }
    }
    Some(out)
}

/// Writes two digits for every byte.
pub fn hex(bytes: &[u8], separator: &str) -> String {
    let mut out = String::with_capacity(bytes.len() * (2 + separator.len()));
    for (index, byte) in bytes.iter().enumerate() {
        if index > 0 {
            out.push_str(separator);
        }
        for digit in [byte >> 4, byte & 15] {
            out.push(char::from(b"0123456789abcdef"[usize::from(digit)]));
        }
    }
    out
}

/// Methods of `bytes` that need no receiver.
pub static STATIC: &[Native] = natives! {
    "fromhex"("text") 1 |_, args| {
        let text = text(&args[0], "fromhex()")?;
        from_hex(&text)
            .map(value)
            .ok_or_else(|| value_error("fromhex() expects pairs of hexadecimal digits"))
    };
};

/// Methods of `bytes`.
pub static METHODS: &[Native] = natives! {
    "capitalize"("self") 1 |_, args| Ok(value(capitalize(this(args)?)));
    "center"("self", "width", "fillbyte") 2 |_, args| pad(args, true, true, "center()");
    "count"("self", "sub", "start", "end") 2 |_, args| {
        let this = this(args)?;
        let part = pattern(&args[1], "count()")?;
        let span = span(args, 2, this.len(), "count()")?;
        Ok(Value::len(count_in(this, &part, span)))
    };
    "decode"("self", "encoding", "errors") 1 |_, args| {
        let (encoding, errors) = codec(args)?;
        decode(this(args)?, &encoding, &errors)
    };
    "endswith"("self", "suffix", "start", "end") 2 |_, args| affix(args, "endswith()", |bytes, part| {
        bytes.ends_with(part)
    });
    "expandtabs"("self", "tabsize") 1 |_, args| {
        let size = given(args, 1).map_or(Ok(8), width)?;
        Ok(value(expand_tabs(this(args)?, size)))
    };
    "find"("self", "sub", "start", "end") 2 |_, args| {
        Ok(locate(args, false, "find()")?.map_or(Value::Int(-1), Value::len))
    };
    "hex"("self", "sep") 1 |_, args| {
        let separator = given(args, 1).map(|value| text(value, "hex()")).transpose()?;
        let separator = separator.as_deref().map_or("", |separator| separator);
        Ok(Value::str(hex(this(args)?, separator)))
    };
    "index"("self", "sub", "start", "end") 2 |_, args| {
        locate(args, false, "index()")?
            .map(Value::len)
            .ok_or_else(|| value_error("subsection not found"))
    };
    "isalnum"("self") 1 |_, args| all_bytes(args, u8::is_ascii_alphanumeric);
    "isalpha"("self") 1 |_, args| all_bytes(args, u8::is_ascii_alphabetic);
    "isascii"("self") 1 |_, args| Ok(Value::Bool(this(args)?.is_ascii()));
    "isdigit"("self") 1 |_, args| all_bytes(args, u8::is_ascii_digit);
    "islower"("self") 1 |_, args| Ok(Value::Bool(is_cased_as(this(args)?, false)));
    "isspace"("self") 1 |_, args| all_bytes(args, |byte| is_space(*byte));
    "istitle"("self") 1 |_, args| Ok(Value::Bool(is_title(this(args)?)));
    "isupper"("self") 1 |_, args| Ok(Value::Bool(is_cased_as(this(args)?, true)));
    "join"("self", "items") 2 |vm, args| {
        let separator = this(args)?;
        let items = vm.collect(&args[1])?;
        let items: Result<Vec<&Rc<Bytes>>> =
            items.iter().map(|item| bytes(item, "join()")).collect();
        let items: Vec<&[u8]> = items?.into_iter().map(|item| &***item).collect();
        Ok(value(items.join(&***separator)))
    };
    "ljust"("self", "width", "fillbyte") 2 |_, args| pad(args, false, true, "ljust()");
    "lower"("self") 1 |_, args| Ok(value(this(args)?.to_ascii_lowercase()));
    "lstrip"("self", "chars") 1 |_, args| strip(args, true, false);
    "partition"("self", "sep") 2 |_, args| {
        let (bytes, separator) = (this(args)?, separator(&args[1])?);
        let parts = match memmem::find(bytes, &separator) {
            Some(index) => [
                bytes.slice(..index),
                Bytes::clone(&separator),
                bytes.slice(index + separator.len()..),
            ],
            None => [Bytes::clone(bytes), Bytes::new(), Bytes::new()],
        };
        Ok(Value::tuple(parts.map(value).to_vec()))
    };
    "removeprefix"("self", "prefix") 2 |_, args| {
        let (this, part) = (this(args)?, bytes(&args[1], "removeprefix()")?);
        let start = if this.starts_with(part) { part.len() } else { 0 };
        Ok(value(this.slice(start..)))
    };
    "removesuffix"("self", "suffix") 2 |_, args| {
        let (this, part) = (this(args)?, bytes(&args[1], "removesuffix()")?);
        let cut = if this.ends_with(part) { part.len() } else { 0 };
        Ok(value(this.slice(..this.len() - cut)))
    };
    "replace"("self", "old", "new", "count") 3 replace;
    "rfind"("self", "sub", "start", "end") 2 |_, args| {
        Ok(locate(args, true, "rfind()")?.map_or(Value::Int(-1), Value::len))
    };
    "rindex"("self", "sub", "start", "end") 2 |_, args| {
        locate(args, true, "rindex()")?
            .map(Value::len)
            .ok_or_else(|| value_error("subsection not found"))
    };
    "rjust"("self", "width", "fillbyte") 2 |_, args| pad(args, true, false, "rjust()");
    "rpartition"("self", "sep") 2 |_, args| {
        let (bytes, separator) = (this(args)?, separator(&args[1])?);
        let parts = match memmem::rfind(bytes, &separator) {
            Some(index) => [
                bytes.slice(..index),
                Bytes::clone(&separator),
                bytes.slice(index + separator.len()..),
            ],
            None => [Bytes::new(), Bytes::new(), Bytes::clone(bytes)],
        };
        Ok(Value::tuple(parts.map(value).to_vec()))
    };
    "rsplit"("self", "sep", "maxsplit") 1 rsplit;
    "rstrip"("self", "chars") 1 |_, args| strip(args, false, true);
    "split"("self", "sep", "maxsplit") 1 split;
    "splitlines"("self", "keepends") 1 |vm, args| {
        let keep = match given(args, 1) {
            Some(keep) => vm.truthy(keep)?,
            None => false,
        };
        let lines = split_lines(this(args)?, keep);
        Ok(Value::list(lines.into_iter().map(|line| value(line.to_vec())).collect()))
    };
    "startswith"("self", "prefix", "start", "end") 2 |_, args| affix(args, "startswith()", |bytes, part| {
        bytes.starts_with(part)
    });
    "strip"("self", "chars") 1 |_, args| strip(args, true, true);
    "swapcase"("self") 1 |_, args| {
        let swapped: Vec<u8> = this(args)?
            .iter()
            .map(|byte| if byte.is_ascii_uppercase() { byte.to_ascii_lowercase() } else { byte.to_ascii_uppercase() })
            .collect();
        Ok(value(swapped))
    };
    "title"("self") 1 |_, args| Ok(value(title(this(args)?)));
    "translate"("self", "table", "delete") 2 translate;
    "upper"("self") 1 |_, args| Ok(value(this(args)?.to_ascii_uppercase()));
    "zfill"("self", "width") 2 |_, args| {
        let this = this(args)?;
        let missing = width(&args[1])?.saturating_sub(this.len());
        let (sign, digits) = match this.first() {
            Some(b'+' | b'-') => this.split_at(1),
            _ => (&[][..], &***this),
        };
        let mut out = sign.to_vec();
        out.extend(std::iter::repeat_n(b'0', missing));
        out.extend_from_slice(digits);
        Ok(value(out))
    };
};

fn this(args: &[Value]) -> Result<&Rc<Bytes>> {
    bytes(&args[0], "the method")
}

fn affix(args: &[Value], what: &str, test: fn(&[u8], &[u8]) -> bool) -> Result {
    let value = this(args)?;
    let hay = sub_bytes(value, span(args, 2, value.len(), what)?);
    let check = |part: &[u8]| hay.is_some_and(|hay| test(hay, part));
    if let Value::Tuple(parts) = &args[1] {
        for part in parts.iter() {
            if check(bytes(part, what)?) {
                return Ok(Value::Bool(true));
            }
        }
        return Ok(Value::Bool(false));
    }
    Ok(Value::Bool(check(bytes(&args[1], what)?)))
}

/// Returns the bytes of a span, or `None` when the span starts past the bytes.
fn sub_bytes(bytes: &[u8], (start, end): (usize, usize)) -> Option<&[u8]> {
    (start <= end && start <= bytes.len()).then(|| &bytes[start..end])
}

/// Finds a part and returns its position.
fn locate(args: &[Value], reverse: bool, what: &str) -> Result<Option<usize>> {
    let this = this(args)?;
    let part = pattern(&args[1], what)?;
    let span = span(args, 2, this.len(), what)?;
    let Some(hay) = sub_bytes(this, span) else {
        return Ok(None);
    };
    let found = if reverse {
        memmem::rfind(hay, &part)
    } else {
        memmem::find(hay, &part)
    };
    Ok(found.map(|offset| span.0 + offset))
}

/// Counts the non-overlapping occurrences of a part, as `bytes.count` does.
fn count_in(this: &[u8], part: &[u8], span: (usize, usize)) -> usize {
    match sub_bytes(this, span) {
        None => 0,
        Some(hay) if part.is_empty() => hay.len() + 1,
        Some(hay) => memmem::find_iter(hay, part).count(),
    }
}

fn all_bytes(args: &[Value], test: fn(&u8) -> bool) -> Result {
    let this = this(args)?;
    Ok(Value::Bool(!this.is_empty() && this.iter().all(test)))
}

/// A test of one byte.
type ByteTest = fn(&u8) -> bool;

/// Implements `isupper` and `islower` for ASCII letters.
fn is_cased_as(this: &[u8], upper: bool) -> bool {
    let (same, other): (ByteTest, ByteTest) = if upper {
        (u8::is_ascii_uppercase, u8::is_ascii_lowercase)
    } else {
        (u8::is_ascii_lowercase, u8::is_ascii_uppercase)
    };
    this.iter().any(same) && !this.iter().any(other)
}

/// Implements `istitle` for ASCII letters.
fn is_title(this: &[u8]) -> bool {
    let mut cased = false;
    let mut previous = false;
    for byte in this {
        if byte.is_ascii_uppercase() {
            if previous {
                return false;
            }
            previous = true;
            cased = true;
        } else if byte.is_ascii_lowercase() {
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

fn capitalize(this: &[u8]) -> Vec<u8> {
    this.iter()
        .enumerate()
        .map(|(index, byte)| {
            if index == 0 {
                byte.to_ascii_uppercase()
            } else {
                byte.to_ascii_lowercase()
            }
        })
        .collect()
}

fn title(this: &[u8]) -> Vec<u8> {
    let mut previous = false;
    this.iter()
        .map(|byte| {
            let out = if previous {
                byte.to_ascii_lowercase()
            } else {
                byte.to_ascii_uppercase()
            };
            previous = byte.is_ascii_alphabetic();
            out
        })
        .collect()
}

/// Replaces tabs with spaces up to the next multiple of `size`. Line ends start a new column.
fn expand_tabs(this: &[u8], size: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(this.len());
    let mut column = 0;
    for byte in this {
        match byte {
            b'\t' => {
                if size > 0 {
                    let spaces = size - column % size;
                    out.extend(std::iter::repeat_n(b' ', spaces));
                    column += spaces;
                }
            }
            b'\n' | b'\r' => {
                out.push(*byte);
                column = 0;
            }
            _ => {
                out.push(*byte);
                column += 1;
            }
        }
    }
    out
}

/// Reads the width argument of a padding method.
fn width(value: &Value) -> Result<usize> {
    let width = integer(value, "width")?;
    usize::try_from(width.max(0))
        .ok()
        .filter(|width| *width <= MAX_WIDTH)
        .ok_or_else(|| raise("OverflowError", "width is too large"))
}

/// Pads with one byte, as `center`, `ljust` and `rjust` do.
fn pad(args: &[Value], left: bool, right: bool, what: &str) -> Result {
    let this = this(args)?;
    let fill = match given(args, 2) {
        Some(fill) => match bytes(fill, what) {
            Ok(fill) if fill.len() == 1 => fill[0],
            _ => {
                return Err(type_error(format!(
                    "{what} argument 2 must be a byte string of length 1, not {}",
                    fill.type_name()
                )));
            }
        },
        None => b' ',
    };
    let width = width(&args[1])?;
    let missing = width.saturating_sub(this.len());
    let before = match (left, right) {
        // Python puts the odd byte on the left only when the width is odd too.
        (true, true) => missing / 2 + (missing & width & 1),
        (true, false) => missing,
        _ => 0,
    };
    let mut out = vec![fill; before];
    out.extend_from_slice(this);
    out.extend(std::iter::repeat_n(fill, missing - before));
    Ok(value(out))
}

/// Splits at line ends, which are `\r`, `\n` and `\r\n` for bytes.
fn split_lines(this: &[u8], keep: bool) -> Vec<&[u8]> {
    let mut lines = Vec::new();
    let mut start = 0;
    let mut index = 0;
    while index < this.len() {
        let byte = this[index];
        if byte != b'\r' && byte != b'\n' {
            index += 1;
            continue;
        }
        let mut end = index + 1;
        if byte == b'\r' && this.get(end) == Some(&b'\n') {
            end += 1;
        }
        lines.push(&this[start..if keep { end } else { index }]);
        start = end;
        index = end;
    }
    if start < this.len() {
        lines.push(&this[start..]);
    }
    lines
}

/// Splits at runs of whitespace from the end, as `bytes.rsplit` does.
fn rsplit(_: &mut Vm, args: &[Value]) -> Result {
    let this = this(args)?;
    let limit = limit(args, 2, "rsplit()")?;
    let Some(wanted) = option(args, 1) else {
        let mut parts = Vec::new();
        let mut rest: &[u8] = this;
        let mut splits = 0;
        loop {
            rest = rest.trim_ascii_end();
            if rest.is_empty() {
                break;
            }
            if splits == limit {
                parts.push(rest);
                break;
            }
            splits += 1;
            let start = rest
                .iter()
                .rposition(|byte| is_space(*byte))
                .map_or(0, |index| index + 1);
            parts.push(&rest[start..]);
            rest = &rest[..start];
        }
        parts.reverse();
        return Ok(Value::list(
            parts.into_iter().map(|part| value(part.to_vec())).collect(),
        ));
    };
    let wanted = separator(wanted)?;
    let mut parts = Vec::new();
    let mut end = this.len();
    for index in memmem::rfind_iter(this, &**wanted).take(limit) {
        parts.push(value(this[index + wanted.len()..end].to_vec()));
        end = index;
    }
    parts.push(value(this[..end].to_vec()));
    parts.reverse();
    Ok(Value::list(parts))
}

/// Implements `bytes.translate` with a table of 256 bytes or `None`, and bytes to delete.
fn translate(_: &mut Vm, args: &[Value]) -> Result {
    let this = this(args)?;
    let deleted = match given(args, 2) {
        Some(deleted) => bytes(deleted, "translate()")?.to_vec(),
        None => Vec::new(),
    };
    let table: Option<[u8; 256]> = match option(args, 1) {
        Some(table) => {
            let table: &[u8] = bytes(table, "translate()")?;
            let table: [u8; 256] = table
                .try_into()
                .map_err(|_| value_error("translation table must be 256 characters long"))?;
            Some(table)
        }
        None => None,
    };
    let out = this
        .iter()
        .filter(|byte| !deleted.contains(*byte))
        .map(|byte| {
            table
                .as_ref()
                .map_or(*byte, |table| table[usize::from(*byte)])
        });
    Ok(value(out.collect::<Vec<u8>>()))
}

const fn is_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

fn strip(args: &[Value], start: bool, end: bool) -> Result {
    let this = this(args)?;
    let chars = option(args, 1)
        .map(|chars| bytes(chars, "strip()"))
        .transpose()?;
    let keep = |byte: &u8| !chars.map_or_else(|| is_space(*byte), |chars| chars.contains(byte));
    let first = if start {
        this.iter().position(keep).unwrap_or(this.len())
    } else {
        0
    };
    let last = if end {
        this.iter().rposition(keep).map_or(first, |index| index + 1)
    } else {
        this.len()
    };
    Ok(value(this.slice(first..last)))
}

fn separator(value: &Value) -> Result<Rc<Bytes>> {
    let separator = bytes(value, "separator")?;
    if separator.is_empty() {
        return Err(value_error("empty separator"));
    }
    Ok(Rc::clone(separator))
}

/// Reads a limit, where a negative number means none.
fn limit(args: &[Value], index: usize, what: &str) -> Result<usize> {
    let limit = given(args, index).map_or(Ok(-1), |limit| integer(limit, what))?;
    Ok(usize::try_from(limit).unwrap_or(usize::MAX))
}

fn split(_: &mut Vm, args: &[Value]) -> Result {
    let this = this(args)?;
    let limit = limit(args, 2, "split()")?;
    let mut parts = Vec::new();
    let mut start = 0;
    if let Some(wanted) = option(args, 1) {
        let wanted = separator(wanted)?;
        for index in memmem::find_iter(this, &**wanted).take(limit) {
            parts.push(value(this.slice(start..index)));
            start = index + wanted.len();
        }
        parts.push(value(this.slice(start..)));
        return Ok(Value::list(parts));
    }
    loop {
        let spaces = this[start..].iter().take_while(|byte| is_space(**byte));
        start += spaces.count();
        if start == this.len() {
            return Ok(Value::list(parts));
        }
        let length = this[start..].iter().position(|byte| is_space(*byte));
        let length = length.filter(|_| parts.len() < limit);
        let end = length.map_or(this.len(), |length| start + length);
        parts.push(value(this.slice(start..end)));
        start = end;
    }
}

fn replace(_: &mut Vm, args: &[Value]) -> Result {
    let this = this(args)?;
    let (old, new) = (bytes(&args[1], "replace()")?, bytes(&args[2], "replace()")?);
    let limit = limit(args, 3, "replace()")?;
    let mut out = Vec::with_capacity(this.len());
    let mut start = 0;
    for index in memmem::find_iter(this, &***old).take(limit) {
        out.extend_from_slice(&this[start..index]);
        out.extend_from_slice(new);
        start = index + old.len();
    }
    out.extend_from_slice(&this[start..]);
    Ok(value(out))
}

/// Functions of the module `base64`.
pub static BASE64: &[Native] = natives! {
    "b64decode"("data") 1 |_, args| from_base64(&STANDARD, &args[0]);
    "b64encode"("data") 1 |_, args| {
        Ok(value(STANDARD.encode(&***bytes(&args[0], "b64encode()")?)))
    };
    "urlsafe_b64decode"("data") 1 |_, args| from_base64(&URL_SAFE, &args[0]);
    "urlsafe_b64encode"("data") 1 |_, args| {
        Ok(value(URL_SAFE.encode(&***bytes(&args[0], "urlsafe_b64encode()")?)))
    };
};

fn from_base64(engine: &base64::engine::GeneralPurpose, data: &Value) -> Result {
    let decoded = match data {
        Value::Str(text) => engine.decode(text.as_bytes()),
        data => engine.decode(&***bytes(data, "b64decode()")?),
    };
    decoded
        .map(value)
        .map_err(|error| value_error(format!("invalid base64: {error}")))
}

#[cfg(test)]
mod tests {
    use rsl_types::{Type, native_methods, native_statics};

    use super::*;

    #[test]
    fn the_checker_knows_every_method() {
        let names = |known: rsl_types::NativeNames| -> Vec<&str> {
            known.iter().map(|(name, _)| *name).collect()
        };
        let methods: Vec<&str> = METHODS.iter().map(|native| native.name).collect();
        assert_eq!(
            names(native_methods(&Type::Bytes).unwrap_or_default()),
            methods
        );
        let functions: Vec<&str> = STATIC.iter().map(|native| native.name).collect();
        assert_eq!(names(native_statics(&Type::Bytes)), functions);
    }
}
