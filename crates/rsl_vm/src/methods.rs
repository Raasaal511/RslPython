//! Methods of builtin types.

use std::cell::RefCell;
use std::rc::Rc;

use rsl_bytecode::BinaryOp;

use crate::builtins::{given, integer, natives, option, text};
use crate::dict::Dict;
use crate::error::{Result, raise, type_error, value_error};
use crate::interp::Vm;
use crate::number::Number;
use crate::ops::{position, set_operation};
use crate::value::{BuiltinType, Native, Str, Value};

/// Finds a method of a builtin type.
pub fn find_method(kind: BuiltinType, name: &str) -> Option<&'static Native> {
    let table = match kind {
        BuiltinType::Str => STR,
        BuiltinType::List => LIST,
        BuiltinType::Tuple => TUPLE,
        BuiltinType::Dict => DICT,
        BuiltinType::Set => SET,
        _ => return None,
    };
    table.iter().find(|native| native.name == name)
}

static STR: &[Native] = natives! {
    "capitalize"("self") 1 |_, args| {
        let text = this_str(args)?;
        let mut chars = text.chars();
        let first = chars.next().map_or_else(String::new, |ch| ch.to_uppercase().to_string());
        Ok(Value::str(first + &chars.as_str().to_lowercase()))
    };
    "center"("self", "width", "fill") 2 |_, args| pad(args, true, true);
    "count"("self", "part") 2 |_, args| {
        let (text, part) = (this_str(args)?, text(&args[1], "count()")?);
        Ok(Value::len(if part.is_empty() {
            text.char_count() + 1
        } else {
            text.matches(&**part).count()
        }))
    };
    "endswith"("self", "suffix") 2 |_, args| {
        affix(args, "endswith()", |text, part| text.ends_with(part))
    };
    "find"("self", "part") 2 |_, args| Ok(find(args)?.map_or(Value::Int(-1), Value::len));
    "format"("self") 1 |_, _| Err(type_error("str.format() is not supported, use an f-string"));
    "index"("self", "part") 2 |_, args| {
        find(args)?.map(Value::len).ok_or_else(|| value_error("substring not found"))
    };
    "isalnum"("self") 1 |_, args| all_chars(args, char::is_alphanumeric);
    "isalpha"("self") 1 |_, args| all_chars(args, char::is_alphabetic);
    "isdigit"("self") 1 |_, args| all_chars(args, |ch| ch.is_ascii_digit());
    "islower"("self") 1 |_, args| {
        let text = this_str(args)?;
        Ok(Value::Bool(text.chars().any(char::is_lowercase) && !text.chars().any(char::is_uppercase)))
    };
    "isspace"("self") 1 |_, args| all_chars(args, char::is_whitespace);
    "isupper"("self") 1 |_, args| {
        let text = this_str(args)?;
        Ok(Value::Bool(text.chars().any(char::is_uppercase) && !text.chars().any(char::is_lowercase)))
    };
    "join"("self", "items") 2 join;
    "ljust"("self", "width", "fill") 2 |_, args| pad(args, false, true);
    "lower"("self") 1 |_, args| Ok(Value::str(this_str(args)?.to_lowercase()));
    "lstrip"("self", "chars") 1 |_, args| strip(args, true, false);
    "partition"("self", "separator") 2 |_, args| {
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
    "rfind"("self", "part") 2 |_, args| {
        let (text, part) = (this_str(args)?, text(&args[1], "rfind()")?);
        Ok(text
            .rfind(&**part)
            .map_or(Value::Int(-1), |offset| Value::len(text[..offset].chars().count())))
    };
    "rjust"("self", "width", "fill") 2 |_, args| pad(args, true, false);
    "rsplit"("self", "separator", "limit") 1 |_, args| split(args, true);
    "rstrip"("self", "chars") 1 |_, args| strip(args, false, true);
    "split"("self", "separator", "limit") 1 |_, args| split(args, false);
    "splitlines"("self") 1 |_, args| {
        Ok(Value::list(this_str(args)?.lines().map(Value::str).collect()))
    };
    "startswith"("self", "prefix") 2 |_, args| {
        affix(args, "startswith()", |text, part| text.starts_with(part))
    };
    "strip"("self", "chars") 1 |_, args| strip(args, true, true);
    "swapcase"("self") 1 |_, args| {
        let swapped = this_str(args)?.chars().flat_map(|ch| {
            if ch.is_uppercase() {
                ch.to_lowercase().collect::<Vec<_>>()
            } else {
                ch.to_uppercase().collect()
            }
        });
        Ok(Value::str(swapped.collect::<String>()))
    };
    "title"("self") 1 |_, args| {
        let mut inside = false;
        let mut out = String::new();
        for ch in this_str(args)?.chars() {
            if inside {
                out.extend(ch.to_lowercase());
            } else {
                out.extend(ch.to_uppercase());
            }
            inside = ch.is_alphabetic();
        }
        Ok(Value::str(out))
    };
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

static LIST: &[Native] = natives! {
    "append"("self", "item") 2 |_, args| {
        this_list(args)?.borrow_mut().push(args[1].clone());
        Ok(Value::None)
    };
    "clear"("self") 1 |_, args| {
        let old = this_list(args)?.take();
        drop(old);
        Ok(Value::None)
    };
    "copy"("self") 1 |_, args| Ok(Value::list(this_list(args)?.borrow().clone()));
    "count"("self", "item") 2 |vm, args| {
        let items = this_list(args)?.borrow().clone();
        count(vm, &items, &args[1])
    };
    "extend"("self", "items") 2 |vm, args| {
        let added = vm.collect(&args[1])?;
        this_list(args)?.borrow_mut().extend(added);
        Ok(Value::None)
    };
    "index"("self", "item") 2 |vm, args| {
        let items = this_list(args)?.borrow().clone();
        index_of(vm, &items, &args[1])
    };
    "insert"("self", "index", "item") 3 |_, args| {
        let index = integer(&args[1], "insert()")?;
        let mut items = this_list(args)?.borrow_mut();
        let length = items.len();
        let index = if index < 0 {
            let offset = usize::try_from(index.unsigned_abs()).unwrap_or(usize::MAX);
            length.saturating_sub(offset)
        } else {
            usize::try_from(index).unwrap_or(usize::MAX).min(length)
        };
        items.insert(index, args[2].clone());
        Ok(Value::None)
    };
    "pop"("self", "index") 1 |_, args| {
        let mut items = this_list(args)?.borrow_mut();
        if items.is_empty() {
            return Err(raise("IndexError", "pop from empty list"));
        }
        let index = match given(args, 1) {
            Some(index) => position(index, items.len(), "pop")?,
            None => items.len() - 1,
        };
        Ok(items.remove(index))
    };
    "remove"("self", "item") 2 |vm, args| {
        let items = this_list(args)?.borrow().clone();
        let index = index_of(vm, &items, &args[1])?;
        vm.del_index(&args[0], &index)?;
        Ok(Value::None)
    };
    "reverse"("self") 1 |_, args| {
        this_list(args)?.borrow_mut().reverse();
        Ok(Value::None)
    };
    "sort"("self", "key", "reverse") 1 |vm, args| {
        // The list stays readable while a key function runs.
        let items = this_list(args)?.borrow().clone();
        let sorted = vm.sort(items, args.get(1), args.get(2))?;
        let old = this_list(args)?.replace(sorted);
        drop(old);
        Ok(Value::None)
    };
};

static TUPLE: &[Native] = natives! {
    "count"("self", "item") 2 |vm, args| count(vm, this_tuple(args)?, &args[1]);
    "index"("self", "item") 2 |vm, args| index_of(vm, this_tuple(args)?, &args[1]);
};

static DICT: &[Native] = natives! {
    "clear"("self") 1 clear;
    "copy"("self") 1 |_, args| Ok(Value::dict(this_dict(args)?.borrow().clone()));
    "get"("self", "key", "default") 2 |_, args| {
        let found = this_dict(args)?.borrow().get(&args[1])?.cloned();
        Ok(found.unwrap_or_else(|| given(args, 2).cloned().unwrap_or(Value::None)))
    };
    "items"("self") 1 |_, args| {
        let pairs = this_dict(args)?
            .borrow()
            .iter()
            .map(|(key, value)| Value::tuple(vec![key.clone(), value.clone()]))
            .collect();
        Ok(Value::list(pairs))
    };
    "keys"("self") 1 |_, args| Ok(Value::list(keys(&this_dict(args)?.borrow())));
    "pop"("self", "key", "default") 2 |vm, args| {
        let removed = this_dict(args)?.borrow_mut().remove(&args[1])?;
        match (removed, given(args, 2)) {
            (Some((_, value)), _) => Ok(value),
            (None, Some(default)) => Ok(default.clone()),
            (None, None) => Err(vm.key_error(&args[1])),
        }
    };
    "popitem"("self") 1 |_, args| {
        let last = this_dict(args)?.borrow_mut().pop_last();
        last.map(|(key, value)| Value::tuple(vec![key, value]))
            .ok_or_else(|| raise("KeyError", "popitem(): dictionary is empty"))
    };
    "setdefault"("self", "key", "default") 2 |_, args| {
        let dict = this_dict(args)?;
        if let Some(value) = dict.borrow().get(&args[1])? {
            return Ok(value.clone());
        }
        let value = given(args, 2).cloned().unwrap_or(Value::None);
        dict.borrow_mut().insert(args[1].clone(), value.clone())?;
        Ok(value)
    };
    "update"("self", "other") 2 |_, args| {
        let Value::Dict(other) = &args[1] else {
            return Err(type_error("update() expected a dict"));
        };
        let other = other.borrow().clone();
        let mut dict = this_dict(args)?.borrow_mut();
        for (key, value) in other.iter() {
            dict.insert(key.clone(), value.clone())?;
        }
        Ok(Value::None)
    };
    "values"("self") 1 |_, args| {
        let values = this_dict(args)?.borrow().iter().map(|(_, value)| value.clone()).collect();
        Ok(Value::list(values))
    };
};

static SET: &[Native] = natives! {
    "add"("self", "item") 2 |_, args| {
        this_dict(args)?.borrow_mut().insert(args[1].clone(), Value::None)?;
        Ok(Value::None)
    };
    "clear"("self") 1 clear;
    "copy"("self") 1 |_, args| Ok(Value::set(this_dict(args)?.borrow().clone()));
    "difference"("self", "other") 2 |vm, args| combine(vm, args, BinaryOp::Sub);
    "discard"("self", "item") 2 |_, args| {
        this_dict(args)?.borrow_mut().remove(&args[1])?;
        Ok(Value::None)
    };
    "intersection"("self", "other") 2 |vm, args| combine(vm, args, BinaryOp::BitAnd);
    "isdisjoint"("self", "other") 2 |vm, args| {
        let common = combine(vm, args, BinaryOp::BitAnd)?;
        Ok(Value::Bool(!common.is_truthy()))
    };
    "issubset"("self", "other") 2 |vm, args| {
        let other = to_set(vm, &args[1])?;
        vm.compare(BinaryOp::LtEq, &args[0], &other).map(Value::Bool)
    };
    "issuperset"("self", "other") 2 |vm, args| {
        let other = to_set(vm, &args[1])?;
        vm.compare(BinaryOp::GtEq, &args[0], &other).map(Value::Bool)
    };
    "pop"("self") 1 |_, args| {
        let last = this_dict(args)?.borrow_mut().pop_last();
        last.map(|(key, _)| key)
            .ok_or_else(|| raise("KeyError", "pop from an empty set"))
    };
    "remove"("self", "item") 2 |vm, args| {
        let removed = this_dict(args)?.borrow_mut().remove(&args[1])?;
        removed.map(|_| Value::None).ok_or_else(|| vm.key_error(&args[1]))
    };
    "symmetric_difference"("self", "other") 2 |vm, args| combine(vm, args, BinaryOp::BitXor);
    "union"("self", "other") 2 |vm, args| combine(vm, args, BinaryOp::BitOr);
    "update"("self", "items") 2 |vm, args| {
        let items = vm.collect(&args[1])?;
        let mut set = this_dict(args)?.borrow_mut();
        for item in items {
            set.insert(item, Value::None)?;
        }
        Ok(Value::None)
    };
};

// Receivers -------------------------------------------------------------------------------------

fn this_str(args: &[Value]) -> Result<&Rc<Str>> {
    match &args[0] {
        Value::Str(text) => Ok(text),
        other => Err(wrong_receiver("str", other)),
    }
}

fn this_list(args: &[Value]) -> Result<&Rc<RefCell<Vec<Value>>>> {
    match &args[0] {
        Value::List(items) => Ok(items),
        other => Err(wrong_receiver("list", other)),
    }
}

fn this_tuple(args: &[Value]) -> Result<&[Value]> {
    match &args[0] {
        Value::Tuple(items) => Ok(items),
        other => Err(wrong_receiver("tuple", other)),
    }
}

/// Dicts and sets share their storage.
fn this_dict(args: &[Value]) -> Result<&Rc<RefCell<Dict>>> {
    match &args[0] {
        Value::Dict(items) | Value::Set(items) => Ok(items),
        other => Err(wrong_receiver("dict or set", other)),
    }
}

fn wrong_receiver(expected: &str, found: &Value) -> Box<crate::error::Raise> {
    type_error(format!(
        "method expects `{expected}`, found `{}`",
        found.type_name()
    ))
}

// Shared helpers --------------------------------------------------------------------------------

fn clear(_: &mut Vm, args: &[Value]) -> Result {
    let old = this_dict(args)?.take();
    drop(old);
    Ok(Value::None)
}

fn keys(items: &Dict) -> Vec<Value> {
    items.iter().map(|(key, _)| key.clone()).collect()
}

fn count(vm: &mut Vm, items: &[Value], wanted: &Value) -> Result {
    let mut found = 0;
    for item in items {
        found += usize::from(vm.equal(item, wanted)?);
    }
    Ok(Value::len(found))
}

fn index_of(vm: &mut Vm, items: &[Value], wanted: &Value) -> Result {
    for (index, item) in items.iter().enumerate() {
        if vm.equal(item, wanted)? {
            return Ok(Value::len(index));
        }
    }
    let wanted = vm.repr(wanted)?;
    Err(value_error(format!("{wanted} is not in the sequence")))
}

fn to_set(vm: &mut Vm, value: &Value) -> Result {
    if matches!(value, Value::Set(_)) {
        return Ok(value.clone());
    }
    let mut set = Dict::default();
    for item in vm.collect(value)? {
        set.insert(item, Value::None)?;
    }
    Ok(Value::set(set))
}

fn combine(vm: &mut Vm, args: &[Value], op: BinaryOp) -> Result {
    let Value::Set(other) = to_set(vm, &args[1])? else {
        return Ok(Value::None);
    };
    let result = set_operation(op, &this_dict(args)?.borrow(), &other.borrow())?;
    Ok(result.unwrap_or(Value::None))
}

// Strings ---------------------------------------------------------------------------------------

fn all_chars(args: &[Value], test: fn(char) -> bool) -> Result {
    let text = this_str(args)?;
    Ok(Value::Bool(!text.is_empty() && text.chars().all(test)))
}

fn affix(args: &[Value], what: &str, test: fn(&str, &str) -> bool) -> Result {
    let value = this_str(args)?;
    if let Value::Tuple(parts) = &args[1] {
        for part in parts.iter() {
            if test(value, &text(part, what)?) {
                return Ok(Value::Bool(true));
            }
        }
        return Ok(Value::Bool(false));
    }
    Ok(Value::Bool(test(value, &text(&args[1], what)?)))
}

/// Finds a substring and returns its position in characters.
fn find(args: &[Value]) -> Result<Option<usize>> {
    let (text, part) = (this_str(args)?, text(&args[1], "find()")?);
    Ok(text.find(&**part).map(|offset| {
        if text.is_ascii() {
            offset
        } else {
            text[..offset].chars().count()
        }
    }))
}

fn join(vm: &mut Vm, args: &[Value]) -> Result {
    let separator = this_str(args)?;
    let mut out = String::new();
    for (index, item) in vm.collect(&args[1])?.iter().enumerate() {
        if index > 0 {
            out.push_str(separator);
        }
        let Value::Str(item) = item else {
            return Err(type_error(format!(
                "join() expects strings, item {index} is `{}`",
                item.type_name()
            )));
        };
        out.push_str(item);
    }
    Ok(Value::str(out))
}

fn width(value: &Value) -> Result<usize> {
    let width = integer(value, "width")?;
    let width = usize::try_from(width.max(0)).unwrap_or(usize::MAX);
    if width > 1 << 24 {
        return Err(raise("OverflowError", "width is too large"));
    }
    Ok(width)
}

fn pad(args: &[Value], left: bool, right: bool) -> Result {
    let value = this_str(args)?;
    let fill = given(args, 2).map_or_else(
        || Ok(Rc::new(Str::from(" ".to_string()))),
        |fill| text(fill, "fill"),
    )?;
    if fill.char_count() != 1 {
        return Err(type_error("the fill must be a single character"));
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
            .map_or_else(|| ch.is_whitespace(), |chars| chars.contains(ch))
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

fn separator(value: &Value) -> Result<Rc<Str>> {
    let separator = text(value, "separator")?;
    if separator.is_empty() {
        return Err(value_error("empty separator"));
    }
    Ok(separator)
}

fn split(args: &[Value], from_end: bool) -> Result {
    let value = this_str(args)?;
    let limit = match option(args, 2).map(Value::number) {
        None => usize::MAX,
        Some(Some(Number::Int(limit))) => usize::try_from(limit).unwrap_or(usize::MAX),
        Some(_) => return Err(type_error("split() limit must be an integer")),
    };
    let parts: Vec<&str> = match option(args, 1) {
        Some(wanted) => {
            let wanted = separator(wanted)?;
            return Ok(Value::list(if from_end {
                let mut parts: Vec<Value> = value
                    .rsplitn(limit.saturating_add(1), &**wanted)
                    .map(Value::str)
                    .collect();
                parts.reverse();
                parts
            } else {
                value
                    .splitn(limit.saturating_add(1), &**wanted)
                    .map(Value::str)
                    .collect()
            }));
        }
        None => split_whitespace(value, limit, from_end),
    };
    Ok(Value::list(parts.into_iter().map(Value::str).collect()))
}

fn split_whitespace(text: &str, limit: usize, from_end: bool) -> Vec<&str> {
    if limit == usize::MAX {
        return text.split_whitespace().collect();
    }
    let mut parts = Vec::new();
    let mut rest = text.trim();
    while !rest.is_empty() {
        let found = if from_end {
            rest.rfind(char::is_whitespace)
        } else {
            rest.find(char::is_whitespace)
        };
        let Some(offset) = found.filter(|_| parts.len() < limit) else {
            parts.push(rest);
            break;
        };
        if from_end {
            let next = rest[offset..].chars().next().map_or(0, char::len_utf8);
            parts.push(&rest[offset + next..]);
            rest = rest[..offset].trim_end();
        } else {
            parts.push(&rest[..offset]);
            rest = rest[offset..].trim_start();
        }
    }
    if from_end {
        parts.reverse();
    }
    parts
}
