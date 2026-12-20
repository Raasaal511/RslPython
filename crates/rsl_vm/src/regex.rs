//! Module `re`: regular expressions with the syntax of Python, run by `fancy-regex`.
//!
//! Simple patterns run in the linear engine of the crate. Patterns with back-references, look-around
//! and the like backtrack, and the limit of the crate stops a pattern that never ends.

mod objects;
mod syntax;
mod template;

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, OnceLock};

use fancy_regex::{Regex, RegexBuilder, RegexInput};

use crate::builtins::{integer, natives, option};
use crate::dict::Dict;
use crate::error::{Result, raise, type_error, value_error};
use crate::http::{match_value, pattern_of, pattern_value};
use crate::interp::Vm;
use crate::value::{BuiltinType, Iter, Native, Str, Value};

pub use objects::{MatchData, match_attribute, match_repr, match_subscript, pattern_attribute};
use syntax::{ASCII, DEBUG, DOTALL, IGNORECASE, LOCALE, MULTILINE, UNICODE, VERBOSE};
use template::{Failure, Piece};

/// Steps that a backtracking search may take before it stops.
const BACKTRACK_LIMIT: usize = 5_000_000;
/// Bytes that a compiled pattern may take. `\w{1,1000}` needs about half of it.
const SIZE_LIMIT: usize = 100 << 20;
/// Patterns kept by one interpreter, as in Python.
const CACHE_SIZE: usize = 512;
const NO_BYTES: &str = "re does not support bytes, use str";

/// Byte positions of the whole match and of every group.
pub type Spans = Vec<Option<(usize, usize)>>;

/// A compiled pattern.
#[derive(Debug)]
pub struct Pattern {
    source: String,
    flags: i64,
    groups: usize,
    names: Vec<(String, usize)>,
    parents: Vec<usize>,
    /// Pattern in the syntax of the crate.
    translated: String,
    search: Regex,
    /// Same pattern that must end where the text ends.
    full: OnceLock<Option<Regex>>,
    /// Same pattern that refuses empty matches.
    nonempty: OnceLock<Option<Regex>>,
}

fn build(source: &str, not_empty: bool) -> std::result::Result<Regex, fancy_regex::Error> {
    RegexBuilder::new(source)
        .backtrack_limit(BACKTRACK_LIMIT)
        .delegate_size_limit(SIZE_LIMIT)
        .find_not_empty(not_empty)
        .build()
}

/// The syntax is checked already, so the engine itself only refuses the size.
fn build_error(error: &fancy_regex::Error) -> String {
    match error {
        fancy_regex::Error::CompileError(inner)
            if matches!(**inner, fancy_regex::CompileError::InnerError(_)) =>
        {
            "regular expression is too large".to_string()
        }
        other => other.to_string(),
    }
}

fn engine_error(error: fancy_regex::Error) -> Box<crate::error::Raise> {
    match error {
        fancy_regex::Error::RuntimeError(fancy_regex::RuntimeError::BacktrackLimitExceeded) => {
            raise(
                "RuntimeError",
                "regular expression is too complex: backtracking limit exceeded",
            )
        }
        other => raise(
            "RuntimeError",
            format!("regular expression failed: {other}"),
        ),
    }
}

impl Pattern {
    fn new(source: &str, flags: i64) -> Result<Self> {
        if flags & LOCALE != 0 {
            return Err(value_error("cannot use LOCALE flag with a str pattern"));
        }
        if flags & ASCII != 0 && flags & UNICODE != 0 {
            return Err(value_error("ASCII and UNICODE flags are incompatible"));
        }
        let translated = syntax::translate(source, flags).map_err(|error| {
            let kind = if error.overflow {
                "OverflowError"
            } else {
                "PatternError"
            };
            raise(kind, error.text())
        })?;
        let search = build(&translated.regex, false)
            .map_err(|error| raise("PatternError", build_error(&error)))?;
        Ok(Self {
            source: source.to_string(),
            flags: translated.flags,
            groups: translated.groups,
            names: translated.names,
            parents: translated.parents,
            translated: translated.regex,
            search,
            full: OnceLock::new(),
            nonempty: OnceLock::new(),
        })
    }

    fn full(&self) -> Option<&Regex> {
        self.full
            .get_or_init(|| build(&format!("{}\\z", self.translated), false).ok())
            .as_ref()
    }

    fn nonempty(&self) -> Option<&Regex> {
        self.nonempty
            .get_or_init(|| build(&self.translated, true).ok())
            .as_ref()
    }

    /// Searches from a byte position. An anchored search matches only there.
    fn run(
        &self,
        regex: &Regex,
        text: &str,
        pos: usize,
        anchored: bool,
        groups: bool,
    ) -> Result<Option<Spans>> {
        let input = RegexInput::new(text).from_pos(pos).anchored(anchored);
        if groups {
            let found = regex.captures_input(input).map_err(engine_error)?;
            return Ok(found.map(|caps| {
                (0..=self.groups)
                    .map(|index| caps.get(index).map(|found| (found.start(), found.end())))
                    .collect()
            }));
        }
        let found = regex.find_input(input).map_err(engine_error)?;
        Ok(found.map(|found| vec![Some((found.start(), found.end()))]))
    }
}

/// Patterns by text and flags, and how many there are.
type Cache = (HashMap<String, Vec<(i64, Arc<Pattern>)>>, usize);

thread_local! {
    /// Patterns compiled by this interpreter.
    static CACHE: RefCell<Cache> = RefCell::new((HashMap::new(), 0));
}

/// Compiles a pattern, or takes it from the cache.
fn compile(source: &str, flags: i64) -> Result<Arc<Pattern>> {
    let cached = CACHE.with(|cache| {
        let cache = cache.borrow();
        let found = cache
            .0
            .get(source)?
            .iter()
            .find(|(known, _)| *known == flags);
        found.map(|(_, pattern)| Arc::clone(pattern))
    });
    if let Some(pattern) = cached {
        return Ok(pattern);
    }
    let pattern = Arc::new(Pattern::new(source, flags)?);
    CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.1 >= CACHE_SIZE {
            cache.0.clear();
            cache.1 = 0;
        }
        cache
            .0
            .entry(source.to_string())
            .or_default()
            .push((flags, Arc::clone(&pattern)));
        cache.1 += 1;
    });
    Ok(pattern)
}

fn purge() {
    CACHE.with(|cache| *cache.borrow_mut() = (HashMap::new(), 0));
}

// Arguments ----------------------------------------------------------------------------------

fn string_arg(value: &Value) -> Result<Rc<Str>> {
    match value {
        Value::Str(text) => Ok(Rc::clone(text)),
        Value::Bytes(_) => Err(type_error(NO_BYTES)),
        other => {
            let name = if matches!(other, Value::None) {
                "NoneType".to_string()
            } else {
                other.type_name()
            };
            Err(type_error(format!(
                "expected string or bytes-like object, got '{name}'"
            )))
        }
    }
}

fn pattern_arg(value: &Value, flags: Option<&Value>) -> Result<Arc<Pattern>> {
    let flags = flags.map_or(Ok(0), |flags| integer(flags, "flags"))?;
    match value {
        Value::Str(source) => compile(source, flags),
        Value::Bytes(_) => Err(type_error(NO_BYTES)),
        other => match pattern_of(other) {
            Some(_) if flags != 0 => Err(value_error(
                "cannot process flags argument with a compiled pattern",
            )),
            Some(pattern) => Ok(pattern),
            None => Err(type_error(
                "first argument must be string or compiled pattern",
            )),
        },
    }
}

fn this_pattern(args: &[Value]) -> Result<Arc<Pattern>> {
    pattern_of(&args[0]).ok_or_else(|| type_error("expected a Pattern"))
}

fn count_arg(value: Option<&Value>, what: &str) -> Result<usize> {
    match value {
        None => Ok(0),
        Some(value) => Ok(usize::try_from(integer(value, what)?).unwrap_or(0)),
    }
}

fn position_arg(value: Option<&Value>, what: &str) -> Result<Option<i64>> {
    value.map(|value| integer(value, what)).transpose()
}

// Positions ----------------------------------------------------------------------------------

/// Converts between byte and character positions, moving from the last one asked for.
pub struct Cursor<'a> {
    text: &'a str,
    ascii: bool,
    byte: usize,
    chars: usize,
}

impl<'a> Cursor<'a> {
    pub const fn new(text: &'a str, ascii: bool) -> Self {
        Self {
            text,
            ascii,
            byte: 0,
            chars: 0,
        }
    }

    /// Character position of a byte position.
    pub fn chars_at(&mut self, byte: usize) -> usize {
        if self.ascii {
            return byte;
        }
        if byte >= self.byte {
            let between = self.text.get(self.byte..byte).unwrap_or("");
            self.chars += between.chars().count();
        } else {
            let between = self.text.get(byte..self.byte).unwrap_or("");
            self.chars = self.chars.saturating_sub(between.chars().count());
        }
        self.byte = byte;
        self.chars
    }

    /// Byte position of a character position. Positions past the end give the end.
    fn bytes_at(&mut self, chars: usize) -> usize {
        if self.ascii {
            return chars.min(self.text.len());
        }
        while self.chars < chars
            && let Some(c) = self.text[self.byte..].chars().next()
        {
            self.byte += c.len_utf8();
            self.chars += 1;
        }
        while self.chars > chars
            && let Some(c) = self.text[..self.byte].chars().next_back()
        {
            self.byte -= c.len_utf8();
            self.chars -= 1;
        }
        self.byte
    }
}

/// Part of the text that a search may use.
struct Window {
    pos: usize,
    endpos: usize,
    /// Byte positions.
    start: usize,
    end: usize,
}

impl Window {
    fn new(text: &Str, pos: Option<i64>, endpos: Option<i64>, cursor: &mut Cursor) -> Self {
        let length = text.char_count();
        let clamp = |value: i64| usize::try_from(value).unwrap_or(0).min(length);
        let pos = pos.map_or(0, clamp);
        let endpos = endpos.map_or(length, clamp);
        let start = cursor.bytes_at(pos);
        let end = cursor.bytes_at(endpos);
        Self {
            pos,
            endpos,
            start,
            end,
        }
    }

    /// No match can fit.
    const fn is_empty(&self) -> bool {
        self.start > self.end
    }
}

// Searching ----------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum How {
    Match,
    Search,
    Full,
}

fn find_one(
    pattern: &Arc<Pattern>,
    value: &Value,
    pos: Option<&Value>,
    endpos: Option<&Value>,
    how: How,
) -> Result {
    let text = string_arg(value)?;
    let (pos, endpos) = (position_arg(pos, "pos")?, position_arg(endpos, "endpos")?);
    let mut cursor = Cursor::new(&text, text.is_ascii());
    let window = Window::new(&text, pos, endpos, &mut cursor);
    if window.is_empty() {
        return Ok(Value::None);
    }
    let hay = &text[..window.end];
    let found = match how {
        How::Full => match pattern.full() {
            Some(regex) => pattern.run(regex, hay, window.start, true, true)?,
            None => None,
        },
        How::Match => pattern.run(&pattern.search, hay, window.start, true, true)?,
        How::Search => pattern.run(&pattern.search, hay, window.start, false, true)?,
    };
    Ok(found.map_or(Value::None, |spans| {
        match_value(MatchData::new(pattern, &text, &window, &spans, &mut cursor))
    }))
}

/// Finds the matches one after another, with the rules of Python for empty matches.
struct Walk<'a> {
    pattern: &'a Pattern,
    text: &'a str,
    at: usize,
    /// The last match was empty, so the next one must not be empty at the same place.
    advance: bool,
    groups: bool,
    done: bool,
}

impl<'a> Walk<'a> {
    const fn new(pattern: &'a Pattern, text: &'a str, at: usize, groups: bool) -> Self {
        Self {
            pattern,
            text,
            at,
            advance: false,
            groups,
            done: false,
        }
    }

    fn next(&mut self) -> Result<Option<Spans>> {
        if self.done || self.at > self.text.len() {
            return Ok(None);
        }
        let found = if self.advance {
            self.after_empty()?
        } else {
            let (pattern, at) = (self.pattern, self.at);
            pattern.run(&pattern.search, self.text, at, false, self.groups)?
        };
        let Some(spans) = found else {
            self.done = true;
            return Ok(None);
        };
        let (start, end) = spans[0].unwrap_or((self.at, self.at));
        self.at = end;
        self.advance = start == end;
        Ok(Some(spans))
    }

    /// Looks for a match that is not the empty one that was found at this place.
    fn after_empty(&self) -> Result<Option<Spans>> {
        let pattern = self.pattern;
        if let Some(regex) = pattern.nonempty()
            && let Some(found) = pattern.run(regex, self.text, self.at, true, self.groups)?
        {
            return Ok(Some(found));
        }
        let Some(next) = self.text[self.at..]
            .chars()
            .next()
            .map(|c| self.at + c.len_utf8())
        else {
            return Ok(None);
        };
        pattern.run(&pattern.search, self.text, next, false, self.groups)
    }
}

// Most callers hold an optional span, and the map belongs here.
#[allow(clippy::single_option_map)]
fn part(text: &str, span: Option<(usize, usize)>) -> Option<&str> {
    span.map(|(start, end)| &text[start..end])
}

fn str_or_none(text: Option<&str>) -> Value {
    text.map_or(Value::None, Value::str)
}

/// Starts a walk over the window that `pos` and `endpos` give.
fn walk_all<T>(
    pattern: &Arc<Pattern>,
    value: &Value,
    pos: Option<&Value>,
    endpos: Option<&Value>,
    groups: bool,
    each: impl FnOnce(Walk, &Rc<Str>, &Window, &mut Cursor) -> Result<T>,
    empty: T,
) -> Result<T> {
    let text = string_arg(value)?;
    let (pos, endpos) = (position_arg(pos, "pos")?, position_arg(endpos, "endpos")?);
    let mut cursor = Cursor::new(&text, text.is_ascii());
    let window = Window::new(&text, pos, endpos, &mut cursor);
    if window.is_empty() {
        return Ok(empty);
    }
    let walk = Walk::new(pattern, &text[..window.end], window.start, groups);
    each(walk, &text, &window, &mut cursor)
}

fn find_all(
    pattern: &Arc<Pattern>,
    value: &Value,
    pos: Option<&Value>,
    endpos: Option<&Value>,
) -> Result {
    let single = pattern.groups == 1;
    let found = walk_all(
        pattern,
        value,
        pos,
        endpos,
        pattern.groups > 0,
        |mut walk, text, window, _| {
            let hay = &text[..window.end];
            let mut items = Vec::new();
            while let Some(spans) = walk.next()? {
                items.push(match pattern.groups {
                    0 => Value::str(part(hay, spans[0]).unwrap_or("")),
                    _ if single => Value::str(part(hay, spans[1]).unwrap_or("")),
                    _ => Value::tuple(
                        spans[1..]
                            .iter()
                            .map(|span| Value::str(part(hay, *span).unwrap_or("")))
                            .collect(),
                    ),
                });
            }
            Ok(items)
        },
        Vec::new(),
    )?;
    Ok(Value::list(found))
}

fn find_iter(
    pattern: &Arc<Pattern>,
    value: &Value,
    pos: Option<&Value>,
    endpos: Option<&Value>,
) -> Result {
    let found = walk_all(
        pattern,
        value,
        pos,
        endpos,
        true,
        |mut walk, text, window, cursor| {
            let mut items = Vec::new();
            while let Some(spans) = walk.next()? {
                items.push(match_value(MatchData::new(
                    pattern, text, window, &spans, cursor,
                )));
            }
            Ok(items)
        },
        Vec::new(),
    )?;
    Ok(Value::iter(Iter::List(Rc::new(RefCell::new(found)), 0)))
}

fn split(pattern: &Arc<Pattern>, value: &Value, limit: usize) -> Result {
    let text = string_arg(value)?;
    let mut walk = Walk::new(pattern, &text, 0, pattern.groups > 0);
    let (mut items, mut last, mut count) = (Vec::new(), 0, 0);
    while limit == 0 || count < limit {
        let Some(spans) = walk.next()? else { break };
        let (start, end) = spans[0].unwrap_or((last, last));
        items.push(Value::str(&text[last..start]));
        for span in spans.iter().skip(1) {
            items.push(str_or_none(part(&text, *span)));
        }
        last = end;
        count += 1;
    }
    items.push(Value::str(&text[last..]));
    Ok(Value::list(items))
}

// Replacing ----------------------------------------------------------------------------------

enum Filter {
    Pieces(Vec<Piece>),
    Call(Value),
}

fn is_callable(value: &Value) -> bool {
    match value {
        Value::Function(_)
        | Value::Native(_)
        | Value::Method(_)
        | Value::Type(_)
        | Value::Class(_) => true,
        Value::Instance(instance) => instance.class.lookup("__call__").is_some(),
        _ => false,
    }
}

/// Reads a template and turns its failure into an exception.
pub fn read_template(pattern: &Pattern, template: &str) -> Result<Vec<Piece>> {
    if !template.contains('\\') {
        return Ok(vec![Piece::Text(template.to_string())]);
    }
    template::parse(template, pattern.groups, &pattern.names).map_err(|failure| match failure {
        Failure::Pattern(message) => raise("PatternError", message),
        Failure::Index(message) => raise("IndexError", message),
    })
}

/// Writes a template with the groups of one match.
pub fn expand_into(out: &mut String, pieces: &[Piece], text: &str, spans: &Spans) {
    for piece in pieces {
        match piece {
            Piece::Text(literal) => out.push_str(literal),
            Piece::Group(index) => {
                let span = spans.get(*index).copied().flatten();
                out.push_str(part(text, span).unwrap_or(""));
            }
        }
    }
}

fn substitute(
    vm: &mut Vm,
    pattern: &Arc<Pattern>,
    repl: &Value,
    value: &Value,
    limit: usize,
) -> Result<(Value, usize)> {
    let filter = match repl {
        Value::Str(template) => Filter::Pieces(read_template(pattern, template)?),
        other if is_callable(other) => Filter::Call(other.clone()),
        Value::Bytes(_) => return Err(type_error(NO_BYTES)),
        other => {
            return Err(type_error(format!(
                "expected str instance, {} found",
                other.type_name()
            )));
        }
    };
    let text = string_arg(value)?;
    let groups = match &filter {
        Filter::Pieces(pieces) => pieces
            .iter()
            .any(|piece| matches!(piece, Piece::Group(n) if *n > 0)),
        Filter::Call(_) => true,
    };
    let mut walk = Walk::new(pattern, &text, 0, groups);
    let mut cursor = Cursor::new(&text, text.is_ascii());
    let window = Window::new(&text, None, None, &mut cursor);
    let (mut out, mut last, mut count) = (String::new(), 0, 0);
    while limit == 0 || count < limit {
        let Some(spans) = walk.next()? else { break };
        let (start, end) = spans[0].unwrap_or((last, last));
        out.push_str(&text[last..start]);
        match &filter {
            Filter::Pieces(pieces) => expand_into(&mut out, pieces, &text, &spans),
            Filter::Call(function) => {
                let found =
                    match_value(MatchData::new(pattern, &text, &window, &spans, &mut cursor));
                match vm.call(function, vec![found])? {
                    Value::Str(piece) => out.push_str(&piece),
                    Value::None => {}
                    other => {
                        return Err(type_error(format!(
                            "expected str instance, {} found",
                            other.type_name()
                        )));
                    }
                }
            }
        }
        last = end;
        count += 1;
    }
    if count == 0 {
        return Ok((Value::Str(text), 0));
    }
    out.push_str(&text[last..]);
    Ok((Value::str(out), count))
}

fn replaced(vm: &mut Vm, pattern: &Arc<Pattern>, args: &[Value], with_count: bool) -> Result {
    let limit = count_arg(option(args, 3), "count")?;
    let (value, count) = substitute(vm, pattern, &args[1], &args[2], limit)?;
    Ok(if with_count {
        Value::tuple(vec![value, Value::len(count)])
    } else {
        value
    })
}

// Functions ----------------------------------------------------------------------------------

/// `re.escape`: puts a backslash before every character that has a meaning in a pattern.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    for c in text.chars() {
        if "()[]{}?*+-|^$\\.&~# \t\n\r\x0b\x0c".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Names of the module with their values.
pub fn constants() -> Vec<(&'static str, Value)> {
    [
        ("A", ASCII),
        ("ASCII", ASCII),
        ("DEBUG", DEBUG),
        ("I", IGNORECASE),
        ("IGNORECASE", IGNORECASE),
        ("L", LOCALE),
        ("LOCALE", LOCALE),
        ("M", MULTILINE),
        ("MULTILINE", MULTILINE),
        ("S", DOTALL),
        ("DOTALL", DOTALL),
        ("X", VERBOSE),
        ("VERBOSE", VERBOSE),
        ("U", UNICODE),
        ("UNICODE", UNICODE),
        ("NOFLAG", 0),
    ]
    .into_iter()
    .map(|(name, value)| (name, Value::Int(value)))
    .chain([
        ("Pattern", Value::Type(BuiltinType::Pattern)),
        ("Match", Value::Type(BuiltinType::Match)),
    ])
    .collect()
}

fn module_find(args: &[Value], how: How) -> Result {
    let pattern = pattern_arg(&args[0], option(args, 2))?;
    find_one(&pattern, &args[1], None, None, how)
}

/// Functions of the module `re`.
pub static FUNCTIONS: &[Native] = natives! {
    "compile"("pattern", "flags") 1 |_, args| {
        pattern_arg(&args[0], option(args, 1)).map(pattern_value)
    };
    "match"("pattern", "string", "flags") 2 |_, args| module_find(args, How::Match);
    "search"("pattern", "string", "flags") 2 |_, args| module_find(args, How::Search);
    "fullmatch"("pattern", "string", "flags") 2 |_, args| module_find(args, How::Full);
    "findall"("pattern", "string", "flags") 2 |_, args| {
        find_all(&pattern_arg(&args[0], option(args, 2))?, &args[1], None, None)
    };
    "finditer"("pattern", "string", "flags") 2 |_, args| {
        find_iter(&pattern_arg(&args[0], option(args, 2))?, &args[1], None, None)
    };
    "sub"("pattern", "repl", "string", "count", "flags") 3 |vm, args| {
        replaced(vm, &pattern_arg(&args[0], option(args, 4))?, args, false)
    };
    "subn"("pattern", "repl", "string", "count", "flags") 3 |vm, args| {
        replaced(vm, &pattern_arg(&args[0], option(args, 4))?, args, true)
    };
    "split"("pattern", "string", "maxsplit", "flags") 2 |_, args| {
        let limit = count_arg(option(args, 2), "maxsplit")?;
        split(&pattern_arg(&args[0], option(args, 3))?, &args[1], limit)
    };
    "escape"("pattern") 1 |_, args| match &args[0] {
        Value::Str(text) => Ok(Value::str(escape(text))),
        Value::Bytes(_) => Err(type_error(NO_BYTES)),
        other => Err(type_error(format!(
            "expected str, got '{}'",
            other.type_name()
        ))),
    };
    "purge"() 0 |_, _| {
        purge();
        Ok(Value::None)
    };
};

/// Methods of a compiled pattern.
pub static PATTERN: &[Native] = natives! {
    "match"("self", "string", "pos", "endpos") 2 |_, args| {
        find_one(&this_pattern(args)?, &args[1], option(args, 2), option(args, 3), How::Match)
    };
    "search"("self", "string", "pos", "endpos") 2 |_, args| {
        find_one(&this_pattern(args)?, &args[1], option(args, 2), option(args, 3), How::Search)
    };
    "fullmatch"("self", "string", "pos", "endpos") 2 |_, args| {
        find_one(&this_pattern(args)?, &args[1], option(args, 2), option(args, 3), How::Full)
    };
    "findall"("self", "string", "pos", "endpos") 2 |_, args| {
        find_all(&this_pattern(args)?, &args[1], option(args, 2), option(args, 3))
    };
    "finditer"("self", "string", "pos", "endpos") 2 |_, args| {
        find_iter(&this_pattern(args)?, &args[1], option(args, 2), option(args, 3))
    };
    "sub"("self", "repl", "string", "count") 3 |vm, args| {
        replaced(vm, &this_pattern(args)?, args, false)
    };
    "subn"("self", "repl", "string", "count") 3 |vm, args| {
        replaced(vm, &this_pattern(args)?, args, true)
    };
    "split"("self", "string", "maxsplit") 2 |_, args| {
        let limit = count_arg(option(args, 2), "maxsplit")?;
        split(&this_pattern(args)?, &args[1], limit)
    };
};

/// Dictionary of the group names of a pattern.
fn group_index(pattern: &Pattern) -> Value {
    let mut names = Dict::default();
    for (name, index) in &pattern.names {
        names.insert_str(name, Value::len(*index));
    }
    Value::dict(names)
}

/// Repr of a pattern, as `re.compile('a+', re.IGNORECASE)`.
pub fn pattern_repr(pattern: &Pattern) -> String {
    let mut text = crate::format::str_repr(&pattern.source);
    if text.chars().count() > 200 {
        text = text.chars().take(200).collect();
    }
    let names = [
        (IGNORECASE, "IGNORECASE"),
        (LOCALE, "LOCALE"),
        (MULTILINE, "MULTILINE"),
        (DOTALL, "DOTALL"),
        (VERBOSE, "VERBOSE"),
        (DEBUG, "DEBUG"),
        (ASCII, "ASCII"),
    ];
    let mut flags = pattern.flags & !UNICODE;
    let mut parts = Vec::new();
    for (bit, name) in names {
        if flags & bit != 0 {
            parts.push(format!("re.{name}"));
            flags &= !bit;
        }
    }
    if flags != 0 {
        parts.push(format!("{flags:#x}"));
    }
    if parts.is_empty() {
        format!("re.compile({text})")
    } else {
        format!("re.compile({text}, {})", parts.join("|"))
    }
}
