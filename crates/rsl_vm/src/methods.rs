//! Methods of builtin types.

use std::cell::RefCell;
use std::rc::Rc;

use crate::builtins::{given, integer, natives};
use crate::bytes;
use crate::datetime;
use crate::dict::Dict;
use crate::error::{Result, raise, type_error, value_error};
use crate::interp::Vm;
use crate::ops::position;
use crate::value::{BuiltinType, Native, Value};

mod classes;
mod numbers;
mod template;
mod text;
mod unicode;

pub use text::{MAX_WIDTH, span};
use text::{METHODS as STR, SPREAD as STR_SPREAD, STATIC as STR_STATIC};
pub use unicode::{decimal_value, is_printable, is_space};

/// Finds a method of a builtin type.
pub fn find_method(kind: BuiltinType, name: &str) -> Option<&'static Native> {
    let table = match kind {
        BuiltinType::Str => STR,
        BuiltinType::List => LIST,
        BuiltinType::Tuple => TUPLE,
        BuiltinType::Dict => DICT,
        BuiltinType::Set => SET,
        BuiltinType::Bytes => bytes::METHODS,
        BuiltinType::Int => numbers::INT,
        BuiltinType::Float => numbers::FLOAT,
        kind => datetime::methods(kind.moment()?),
    };
    table
        .iter()
        .chain(spread_methods(kind))
        .find(|native| native.name == name)
}

/// Methods that take any number of arguments, and keywords when they say so.
fn spread_methods(kind: BuiltinType) -> &'static [Native] {
    match kind {
        BuiltinType::Str => STR_SPREAD,
        BuiltinType::Dict => DICT_SPREAD,
        BuiltinType::Set => SET_SPREAD,
        _ => &[],
    }
}

/// Reads a name that a builtin type has without a receiver, such as `str.maketrans`.
pub fn static_attribute(kind: BuiltinType, name: &str) -> Option<Value> {
    let table = match kind {
        BuiltinType::Str => STR_STATIC,
        BuiltinType::Dict => DICT_STATIC,
        BuiltinType::Bytes => bytes::STATIC,
        BuiltinType::Int => numbers::INT_STATIC,
        BuiltinType::Float => numbers::FLOAT_STATIC,
        _ => return None,
    };
    table
        .iter()
        .find(|native| native.name == name)
        .map(Value::Native)
}

/// Declares a method that takes any number of arguments. When the first parameter is `**`, the
/// keywords that have no other parameter arrive in a dict in that slot, before the arguments.
pub const fn spread(
    name: &'static str,
    params: &'static [&'static str],
    function: fn(&mut Vm, &[Value]) -> Result,
) -> Native {
    Native {
        name,
        params,
        required: 0,
        variadic: true,
        function,
    }
}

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
    "index"("self", "value", "start", "stop") 2 |vm, args| {
        let items = this_list(args)?.borrow().clone();
        let span = span(args, 2, items.len(), "index()")?;
        match find_in(vm, &items, &args[1], span)? {
            Some(index) => Ok(Value::len(index)),
            None => Err(value_error(format!("{} is not in list", vm.repr(&args[1])?))),
        }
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
    "remove"("self", "value") 2 |vm, args| {
        let items = this_list(args)?.borrow().clone();
        match find_in(vm, &items, &args[1], (0, items.len()))? {
            Some(index) => {
                vm.del_index(&args[0], &Value::len(index))?;
                Ok(Value::None)
            }
            None => Err(value_error("list.remove(x): x not in list")),
        }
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
    "index"("self", "value", "start", "stop") 2 |vm, args| {
        let items = this_tuple(args)?;
        let span = span(args, 2, items.len(), "index()")?;
        match find_in(vm, items, &args[1], span)? {
            Some(index) => Ok(Value::len(index)),
            None => Err(value_error("tuple.index(x): x not in tuple")),
        }
    };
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
    "values"("self") 1 |_, args| {
        let values = this_dict(args)?.borrow().iter().map(|(_, value)| value.clone()).collect();
        Ok(Value::list(values))
    };
};

static DICT_SPREAD: &[Native] = &[spread("update", &["**"], |vm, args| {
    // The keywords come first, then the receiver and at most one other mapping.
    let (keywords, rest) = (&args[0], &args[1..]);
    let dict = this_dict(rest)?;
    if rest.len() > 2 {
        return Err(type_error(format!(
            "update expected at most 1 argument, got {}",
            rest.len() - 1
        )));
    }
    if let Some(other) = rest.get(1) {
        let pairs: Vec<(Value, Value)> = match other {
            Value::Dict(other) => other
                .borrow()
                .iter()
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
            other => pairs_of(vm, other)?,
        };
        for (key, value) in pairs {
            dict.borrow_mut().insert(key, value)?;
        }
    }
    if let Value::Dict(keywords) = keywords {
        let pairs: Vec<(Value, Value)> = keywords
            .borrow()
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        for (key, value) in pairs {
            dict.borrow_mut().insert(key, value)?;
        }
    }
    Ok(Value::None)
})];

static DICT_STATIC: &[Native] = natives! {
    "fromkeys"("iterable", "value") 1 |vm, args| {
        let value = given(args, 1).cloned().unwrap_or(Value::None);
        let mut out = Dict::default();
        for key in vm.collect(&args[0])? {
            out.insert(key, value.clone())?;
        }
        Ok(Value::dict(out))
    };
};

static SET: &[Native] = natives! {
    "add"("self", "item") 2 |_, args| {
        this_dict(args)?.borrow_mut().insert(args[1].clone(), Value::None)?;
        Ok(Value::None)
    };
    "clear"("self") 1 clear;
    "copy"("self") 1 |_, args| Ok(Value::set(this_dict(args)?.borrow().clone()));
    "discard"("self", "item") 2 |_, args| {
        this_dict(args)?.borrow_mut().remove(&args[1])?;
        Ok(Value::None)
    };
    "isdisjoint"("self", "other") 2 |vm, args| {
        let other = items_of(vm, &args[1])?;
        let this = this_dict(args)?.borrow();
        for (key, _) in this.iter() {
            if other.contains(key)? {
                return Ok(Value::Bool(false));
            }
        }
        Ok(Value::Bool(true))
    };
    "issubset"("self", "other") 2 |vm, args| {
        let other = items_of(vm, &args[1])?;
        Ok(Value::Bool(contains_all(&this_dict(args)?.borrow(), &other)?))
    };
    "issuperset"("self", "other") 2 |vm, args| {
        let other = items_of(vm, &args[1])?;
        Ok(Value::Bool(contains_all(&other, &this_dict(args)?.borrow())?))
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
    "symmetric_difference"("self", "other") 2 |vm, args| {
        let other = items_of(vm, &args[1])?;
        Ok(Value::set(symmetric_difference(&this_dict(args)?.borrow(), &other)?))
    };
    "symmetric_difference_update"("self", "other") 2 |vm, args| {
        let other = items_of(vm, &args[1])?;
        let result = symmetric_difference(&this_dict(args)?.borrow(), &other)?;
        *this_dict(args)?.borrow_mut() = result;
        Ok(Value::None)
    };
};

static SET_SPREAD: &[Native] = &[
    spread("difference", &[], |vm, args| {
        let mut out = this_dict(args)?.borrow().clone();
        for other in &args[1..] {
            for item in vm.collect(other)? {
                out.remove(&item)?;
            }
        }
        Ok(Value::set(out))
    }),
    spread("difference_update", &[], |vm, args| {
        let mut out = this_dict(args)?.borrow().clone();
        for other in &args[1..] {
            for item in vm.collect(other)? {
                out.remove(&item)?;
            }
        }
        *this_dict(args)?.borrow_mut() = out;
        Ok(Value::None)
    }),
    spread("intersection", &[], |vm, args| {
        let out = intersection(vm, args)?;
        Ok(Value::set(out))
    }),
    spread("intersection_update", &[], |vm, args| {
        let out = intersection(vm, args)?;
        *this_dict(args)?.borrow_mut() = out;
        Ok(Value::None)
    }),
    spread("union", &[], |vm, args| {
        let mut out = this_dict(args)?.borrow().clone();
        for other in &args[1..] {
            for item in vm.collect(other)? {
                out.insert(item, Value::None)?;
            }
        }
        Ok(Value::set(out))
    }),
    spread("update", &[], |vm, args| {
        for other in &args[1..] {
            for item in vm.collect(other)? {
                this_dict(args)?.borrow_mut().insert(item, Value::None)?;
            }
        }
        Ok(Value::None)
    }),
];

// Receivers -------------------------------------------------------------------------------------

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

/// Builds the error of a method that got the wrong receiver.
pub fn wrong_receiver(expected: &str, found: &Value) -> Box<crate::error::Raise> {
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

/// Finds the first item equal to `wanted` between two positions.
fn find_in(
    vm: &mut Vm,
    items: &[Value],
    wanted: &Value,
    (start, end): (usize, usize),
) -> Result<Option<usize>> {
    let end = end.min(items.len());
    for (index, item) in items.iter().enumerate().take(end).skip(start) {
        if vm.equal(item, wanted)? {
            return Ok(Some(index));
        }
    }
    Ok(None)
}

/// Reads the items of an argument that any iterable can give, as a set.
fn items_of(vm: &mut Vm, value: &Value) -> Result<Dict> {
    let mut set = Dict::default();
    for item in vm.collect(value)? {
        set.insert(item, Value::None)?;
    }
    Ok(set)
}

/// Reads the pairs of an iterable of pairs, as `dict.update` does.
fn pairs_of(vm: &mut Vm, value: &Value) -> Result<Vec<(Value, Value)>> {
    let mut pairs = Vec::new();
    for (index, pair) in vm.collect(value)?.into_iter().enumerate() {
        let items = match &pair {
            Value::List(items) => items.borrow().clone(),
            Value::Tuple(items) => items.to_vec(),
            _ => {
                return Err(type_error(format!(
                    "cannot convert dictionary update sequence element #{index} to a sequence"
                )));
            }
        };
        if items.len() != 2 {
            return Err(value_error(format!(
                "dictionary update sequence element #{index} has length {}; 2 is required",
                items.len()
            )));
        }
        pairs.push((items[0].clone(), items[1].clone()));
    }
    Ok(pairs)
}

fn contains_all(this: &Dict, other: &Dict) -> Result<bool> {
    for (key, _) in this.iter() {
        if !other.contains(key)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn symmetric_difference(this: &Dict, other: &Dict) -> Result<Dict> {
    let mut out = Dict::default();
    for (key, _) in this.iter() {
        if !other.contains(key)? {
            out.insert(key.clone(), Value::None)?;
        }
    }
    for (key, _) in other.iter() {
        if !this.contains(key)? {
            out.insert(key.clone(), Value::None)?;
        }
    }
    Ok(out)
}

/// Returns the items that the receiver and every other argument have.
fn intersection(vm: &mut Vm, args: &[Value]) -> Result<Dict> {
    let mut out = this_dict(args)?.borrow().clone();
    for other in &args[1..] {
        let other = items_of(vm, other)?;
        let mut kept = Dict::default();
        for (key, _) in out.iter() {
            if other.contains(key)? {
                kept.insert(key.clone(), Value::None)?;
            }
        }
        out = kept;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use rsl_types::{Type, builtin_methods};

    use super::*;

    #[test]
    fn the_checker_knows_every_method() {
        for (ty, table, spread) in [
            (Type::Str, STR, STR_SPREAD),
            (Type::List, LIST, &[][..]),
            (Type::Tuple, TUPLE, &[][..]),
            (Type::Dict, DICT, DICT_SPREAD),
            (Type::Set, SET, SET_SPREAD),
            (Type::Int, numbers::INT, &[][..]),
            (Type::Float, numbers::FLOAT, &[][..]),
        ] {
            let mut names: Vec<&str> = table
                .iter()
                .chain(spread)
                .map(|native| native.name)
                .collect();
            names.sort_unstable();
            let mut known = builtin_methods(&ty).unwrap_or_default().to_vec();
            known.sort_unstable();
            assert_eq!(known, names, "{ty}");
        }
    }
}
