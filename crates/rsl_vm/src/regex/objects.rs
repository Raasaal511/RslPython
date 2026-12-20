//! Match objects, and the fields and methods that program code sees on patterns.

use std::rc::Rc;
use std::sync::Arc;

use super::{
    Cursor, PATTERN, Pattern, Spans, Window, expand_into, group_index, part, read_template,
    str_or_none,
};
use crate::builtins::{natives, option, text};
use crate::dict::Dict;
use crate::error::{Result, raise, type_error};
use crate::http::{HostObject, match_of, pattern_value};
use crate::interp::{Vm, bind_method};
use crate::value::{Native, Str, Value};

/// What a successful search found.
#[derive(Debug)]
pub struct MatchData {
    text: Rc<Str>,
    pattern: Arc<Pattern>,
    pos: usize,
    endpos: usize,
    /// Positions in bytes, to cut the text.
    bytes: Spans,
    /// Positions in characters, as a program sees them.
    chars: Spans,
}

impl MatchData {
    pub(super) fn new(
        pattern: &Arc<Pattern>,
        text: &Rc<Str>,
        window: &Window,
        spans: &Spans,
        cursor: &mut Cursor,
    ) -> Self {
        let chars = spans
            .iter()
            .map(|span| span.map(|(start, end)| (cursor.chars_at(start), cursor.chars_at(end))))
            .collect();
        Self {
            text: Rc::clone(text),
            pattern: Arc::clone(pattern),
            pos: window.pos,
            endpos: window.endpos,
            bytes: spans.clone(),
            chars,
        }
    }

    /// Group number for a number or a name.
    fn index(&self, which: &Value) -> Result<usize> {
        let no_group = || raise("IndexError", "no such group");
        match which {
            Value::Int(number) => usize::try_from(*number)
                .ok()
                .filter(|number| *number <= self.pattern.groups)
                .ok_or_else(no_group),
            Value::Bool(flag) => Ok(usize::from(*flag)),
            Value::Str(name) => {
                let found = self
                    .pattern
                    .names
                    .iter()
                    .find(|(known, _)| **known == ***name);
                found.map(|(_, number)| *number).ok_or_else(no_group)
            }
            _ => Err(no_group()),
        }
    }

    fn group_text(&self, group: usize) -> Option<&str> {
        part(&self.text, self.bytes[group])
    }

    fn group_value(&self, group: usize) -> Value {
        str_or_none(self.group_text(group))
    }

    /// Number of the group that was closed last: the last one of those that no other
    /// matched group encloses.
    fn last_index(&self) -> Option<usize> {
        let matched = |group: usize| self.bytes[group].is_some();
        let limit = self.bytes[0].map_or(0, |(_, end)| end);
        (1..=self.pattern.groups)
            .filter(|group| matched(*group))
            .filter(|group| !self.enclosed_by_matched(*group, &matched))
            // A group inside a look-ahead may end past the match, but it closed before it.
            .max_by_key(|group| {
                (
                    self.bytes[*group].map_or(0, |(_, end)| end.min(limit)),
                    *group,
                )
            })
    }

    fn enclosed_by_matched(&self, group: usize, matched: &impl Fn(usize) -> bool) -> bool {
        let mut at = self.pattern.parents[group];
        while at != 0 {
            if matched(at) {
                return true;
            }
            at = self.pattern.parents[at];
        }
        false
    }

    fn span(&self, group: usize) -> (i64, i64) {
        let convert = |value: usize| i64::try_from(value).unwrap_or(i64::MAX);
        self.chars[group].map_or((-1, -1), |(start, end)| (convert(start), convert(end)))
    }
}

fn this_match(args: &[Value]) -> Result<Rc<MatchData>> {
    match_of(&args[0]).ok_or_else(|| type_error("expected a Match"))
}

/// Reads the optional group argument of `start`, `end`, and `span`.
fn group_arg(data: &MatchData, args: &[Value]) -> Result<usize> {
    option(args, 1).map_or(Ok(0), |which| data.index(which))
}

fn default_arg(args: &[Value]) -> Value {
    option(args, 1).cloned().unwrap_or(Value::None)
}

fn group(_: &mut Vm, args: &[Value]) -> Result {
    let data = this_match(args)?;
    match &args[1..] {
        [] => Ok(data.group_value(0)),
        [one] => Ok(data.group_value(data.index(one)?)),
        many => {
            let mut items = Vec::new();
            for which in many {
                items.push(data.group_value(data.index(which)?));
            }
            Ok(Value::tuple(items))
        }
    }
}

static GROUP: Native = Native {
    name: "group",
    // The receiver comes first among the positional arguments.
    params: &[],
    required: 0,
    variadic: true,
    function: group,
};

static MATCH: &[Native] = natives! {
    "groups"("self", "default") 1 |_, args| {
        let data = this_match(args)?;
        let default = default_arg(args);
        let items = (1..=data.pattern.groups)
            .map(|group| data.group_text(group).map_or_else(|| default.clone(), Value::str))
            .collect();
        Ok(Value::tuple(items))
    };
    "groupdict"("self", "default") 1 |_, args| {
        let data = this_match(args)?;
        let default = default_arg(args);
        let mut found = Dict::default();
        for (name, group) in &data.pattern.names {
            let value = data.group_text(*group).map_or_else(|| default.clone(), Value::str);
            found.insert_str(name, value);
        }
        Ok(Value::dict(found))
    };
    "start"("self", "group") 1 |_, args| {
        let data = this_match(args)?;
        Ok(Value::Int(data.span(group_arg(&data, args)?).0))
    };
    "end"("self", "group") 1 |_, args| {
        let data = this_match(args)?;
        Ok(Value::Int(data.span(group_arg(&data, args)?).1))
    };
    "span"("self", "group") 1 |_, args| {
        let data = this_match(args)?;
        let (start, end) = data.span(group_arg(&data, args)?);
        Ok(Value::tuple(vec![Value::Int(start), Value::Int(end)]))
    };
    "expand"("self", "template") 2 |_, args| {
        let data = this_match(args)?;
        let template = text(&args[1], "expand() template")?;
        let pieces = read_template(&data.pattern, &template)?;
        let mut out = String::new();
        expand_into(&mut out, &pieces, &data.text, &data.bytes);
        Ok(Value::str(out))
    };
};

fn method(object: &Rc<HostObject>, table: &'static [Native], name: &str) -> Result {
    table
        .iter()
        .find(|native| native.name == name)
        .map(|native| bind_method(Value::Host(Rc::clone(object)), Value::Native(native)))
        .ok_or_else(|| {
            raise(
                "AttributeError",
                format!(
                    "`{}` object has no attribute `{name}`",
                    object.kind().name()
                ),
            )
        })
}

/// Reads a field or a method of a match.
pub fn match_attribute(object: &Rc<HostObject>, data: &Rc<MatchData>, name: &str) -> Result {
    Ok(match name {
        "string" => Value::Str(Rc::clone(&data.text)),
        "pos" => Value::len(data.pos),
        "endpos" => Value::len(data.endpos),
        "re" => pattern_value(Arc::clone(&data.pattern)),
        "lastindex" => data.last_index().map_or(Value::None, Value::len),
        "lastgroup" => data
            .last_index()
            .and_then(|last| {
                data.pattern
                    .names
                    .iter()
                    .find(|(_, number)| *number == last)
            })
            .map_or(Value::None, |(name, _)| Value::str(name.as_str())),
        "group" => bind_method(Value::Host(Rc::clone(object)), Value::Native(&GROUP)),
        _ => return method(object, MATCH, name),
    })
}

/// `match[group]`.
pub fn match_subscript(data: &MatchData, which: &Value) -> Result {
    Ok(data.group_value(data.index(which)?))
}

/// Text of `repr(match)`.
pub fn match_repr(data: &MatchData) -> String {
    let (start, end) = data.span(0);
    let whole = crate::format::str_repr(data.group_text(0).unwrap_or(""));
    format!("<re.Match object; span=({start}, {end}), match={whole}>")
}

/// Reads a field or a method of a pattern.
pub fn pattern_attribute(object: &Rc<HostObject>, pattern: &Arc<Pattern>, name: &str) -> Result {
    Ok(match name {
        "pattern" => Value::str(pattern.source.as_str()),
        "flags" => Value::Int(pattern.flags),
        "groups" => Value::len(pattern.groups),
        "groupindex" => group_index(pattern),
        _ => return method(object, PATTERN, name),
    })
}
