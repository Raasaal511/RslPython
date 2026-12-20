//! Types of the language and what is known about builtin methods.

use std::fmt;

use crate::native::{self, Moment};

/// Literals that mix more types than this are treated as a collection of unknown elements.
const MAX_MEMBERS: usize = 8;

/// Language type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Type {
    /// Dynamic / unknown.
    Any,
    /// Integer.
    Int,
    /// Float.
    Float,
    /// String.
    Str,
    /// Bytes.
    Bytes,
    /// Type of the module `datetime`.
    Moment(Moment),
    /// Boolean.
    Bool,
    /// None.
    None,
    /// List of unknown elements.
    List,
    /// Tuple of unknown elements.
    Tuple,
    /// Dict of unknown keys and values.
    Dict,
    /// Set of unknown elements.
    Set,
    /// Instance of a class.
    Class(String),
    /// `list[T]`.
    ListOf(Box<Self>),
    /// `set[T]`.
    SetOf(Box<Self>),
    /// `dict[K, V]`.
    DictOf(Box<(Self, Self)>),
    /// `tuple[A, B]`.
    TupleOf(Vec<Self>),
    /// `tuple[T, ...]`.
    TupleAll(Box<Self>),
    /// `A | B`. Built by `Type::union`, which keeps the members flat and distinct. Without
    /// members it is the type of the elements of an empty collection.
    Union(Vec<Self>),
}

impl Type {
    /// Parses a builtin type annotation name.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "Any" => Self::Any,
            "int" => Self::Int,
            "float" => Self::Float,
            "str" => Self::Str,
            "bytes" => Self::Bytes,
            "bool" => Self::Bool,
            "None" => Self::None,
            "list" => Self::List,
            "tuple" => Self::Tuple,
            "dict" => Self::Dict,
            "set" => Self::Set,
            _ => return Option::None,
        })
    }

    /// List with known elements.
    #[must_use]
    pub fn list_of(item: Self) -> Self {
        if item.is_any() {
            return Self::List;
        }
        Self::ListOf(Box::new(item))
    }

    /// Set with known elements.
    #[must_use]
    pub fn set_of(item: Self) -> Self {
        if item.is_any() {
            return Self::Set;
        }
        Self::SetOf(Box::new(item))
    }

    /// Dict with known keys and values.
    #[must_use]
    pub fn dict_of(key: Self, value: Self) -> Self {
        if key.is_any() && value.is_any() {
            return Self::Dict;
        }
        Self::DictOf(Box::new((key, value)))
    }

    /// Tuple of any length with known elements.
    #[must_use]
    pub fn tuple_all(item: Self) -> Self {
        if item.is_any() {
            return Self::Tuple;
        }
        Self::TupleAll(Box::new(item))
    }

    /// Type of a value that has one of several types.
    #[must_use]
    pub fn union(types: impl IntoIterator<Item = Self>) -> Self {
        let mut members = Vec::new();
        for ty in types {
            let parts = match ty {
                Self::Any => return Self::Any,
                Self::Union(parts) => parts,
                ty => vec![ty],
            };
            for part in parts {
                if !members.contains(&part) {
                    members.push(part);
                }
            }
            if members.len() > MAX_MEMBERS {
                return Self::Any;
            }
        }
        if members.len() == 1 {
            return members.remove(0);
        }
        // `None` reads best at the end.
        members.sort_by_key(|member| *member == Self::None);
        Self::Union(members)
    }

    /// Types that a value of this type may have.
    #[must_use]
    pub fn members(&self) -> &[Self] {
        match self {
            Self::Union(members) => members,
            ty => std::slice::from_ref(ty),
        }
    }

    /// Returns true when the value may be `None` or something else.
    #[must_use]
    pub fn is_optional(&self) -> bool {
        matches!(self, Self::Union(members) if members.contains(&Self::None))
    }

    /// The same type without `None`.
    #[must_use]
    pub fn without_none(&self) -> Self {
        if !self.is_optional() {
            return self.clone();
        }
        Self::union(
            self.members()
                .iter()
                .filter(|ty| **ty != Self::None)
                .cloned(),
        )
    }

    /// Returns true when this type still needs a runtime representation check.
    #[must_use]
    pub const fn is_any(&self) -> bool {
        matches!(self, Self::Any)
    }

    /// Returns true for a type that no value has.
    const fn is_never(&self) -> bool {
        matches!(self, Self::Union(members) if members.is_empty())
    }

    pub(crate) const fn is_number(&self) -> bool {
        matches!(self, Self::Int | Self::Float)
    }

    /// Type of the values a loop over this value produces.
    #[must_use]
    pub fn element(&self) -> Self {
        let item = match self {
            Self::Str => Self::Str,
            Self::Bytes => Self::Int,
            Self::ListOf(item) | Self::SetOf(item) | Self::TupleAll(item) => (**item).clone(),
            Self::DictOf(pair) => pair.0.clone(),
            Self::TupleOf(items) => Self::union(items.iter().cloned()),
            _ => Self::Any,
        };
        if item.is_never() { Self::Any } else { item }
    }
}

impl fmt::Display for Type {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let joined = |types: &[Self], separator: &str| {
            let texts: Vec<String> = types.iter().map(ToString::to_string).collect();
            texts.join(separator)
        };
        match self {
            Self::Any => f.write_str("Any"),
            Self::Int => f.write_str("int"),
            Self::Float => f.write_str("float"),
            Self::Str => f.write_str("str"),
            Self::Bytes => f.write_str("bytes"),
            Self::Moment(kind) => f.write_str(kind.name()),
            Self::Bool => f.write_str("bool"),
            Self::None => f.write_str("None"),
            Self::List => f.write_str("list"),
            Self::Tuple => f.write_str("tuple"),
            Self::Dict => f.write_str("dict"),
            Self::Set => f.write_str("set"),
            Self::Class(name) => f.write_str(name),
            Self::ListOf(item) if item.is_never() => f.write_str("list"),
            Self::ListOf(item) => write!(f, "list[{item}]"),
            Self::SetOf(item) => write!(f, "set[{item}]"),
            Self::DictOf(pair) if pair.0.is_never() => f.write_str("dict"),
            Self::DictOf(pair) => write!(f, "dict[{}, {}]", pair.0, pair.1),
            Self::TupleOf(items) if items.is_empty() => f.write_str("tuple"),
            Self::TupleOf(items) => write!(f, "tuple[{}]", joined(items, ", ")),
            Self::TupleAll(item) => write!(f, "tuple[{item}, ...]"),
            Self::Union(members) => f.write_str(&joined(members, " | ")),
        }
    }
}

/// What a builtin method expects and returns.
#[derive(Debug)]
pub struct MethodSig {
    /// Types of the first positional arguments.
    pub params: Vec<Type>,
    /// Result.
    pub returns: Type,
}

/// Describes a call of a builtin method, or returns `None` when nothing is known about it.
///
/// `args` are the types of the positional arguments.
#[must_use]
pub fn builtin_method(target: &Type, name: &str, args: &[Type]) -> Option<MethodSig> {
    let (params, returns) = match target {
        Type::Str => (Vec::new(), string_method(name)?),
        Type::Float => (
            Vec::new(),
            match name {
                "conjugate" => Type::Float,
                "hex" => Type::Str,
                "is_integer" => Type::Bool,
                "as_integer_ratio" => Type::TupleOf(vec![Type::Int; 2]),
                _ => return None,
            },
        ),
        Type::Int => (
            Vec::new(),
            match name {
                "bit_count" | "bit_length" | "conjugate" => Type::Int,
                "to_bytes" => Type::Bytes,
                "is_integer" => Type::Bool,
                "as_integer_ratio" => Type::TupleOf(vec![Type::Int; 2]),
                _ => return None,
            },
        ),
        Type::Bytes | Type::Moment(_) => return native::method(target, name),
        Type::ListOf(item) => {
            let item = (**item).clone();
            match name {
                "append" | "remove" => (vec![item], Type::None),
                "insert" => (vec![Type::Any, item], Type::None),
                "extend" => (iterable(args, item), Type::None),
                "pop" => (Vec::new(), item),
                "index" | "count" => (Vec::new(), Type::Int),
                "copy" => (Vec::new(), target.clone()),
                "sort" | "reverse" | "clear" => (Vec::new(), Type::None),
                _ => return None,
            }
        }
        Type::SetOf(item) => {
            let item = (**item).clone();
            match name {
                "add" => (vec![item], Type::None),
                "discard" | "remove" => (Vec::new(), Type::None),
                "pop" => (Vec::new(), item),
                "copy" => (Vec::new(), target.clone()),
                _ => return None,
            }
        }
        Type::DictOf(pair) => {
            let (key, value) = (**pair).clone();
            let default = args.get(1).cloned();
            match name {
                "get" => {
                    let default = default.unwrap_or(Type::None);
                    (Vec::new(), Type::union([value, default]))
                }
                "pop" => {
                    let types = std::iter::once(value).chain(default);
                    (Vec::new(), Type::union(types))
                }
                "setdefault" => (vec![key, value.clone()], value),
                "update" => (vec![target.clone()], Type::None),
                "clear" => (Vec::new(), Type::None),
                "copy" => (Vec::new(), target.clone()),
                "keys" => (Vec::new(), Type::list_of(key)),
                "values" => (Vec::new(), Type::list_of(value)),
                "items" => (Vec::new(), Type::list_of(Type::TupleOf(vec![key, value]))),
                _ => return None,
            }
        }
        _ => return None,
    };
    Some(MethodSig { params, returns })
}

/// Names of the methods of a builtin type, or `None` when the type is not known well enough.
#[must_use]
pub const fn builtin_methods(ty: &Type) -> Option<&'static [&'static str]> {
    Some(match ty {
        Type::Int => &[
            "as_integer_ratio",
            "bit_count",
            "bit_length",
            "conjugate",
            "is_integer",
            "to_bytes",
        ],
        Type::Float => &["as_integer_ratio", "conjugate", "hex", "is_integer"],
        Type::Bool => &[],
        Type::Str => &[
            "capitalize",
            "casefold",
            "center",
            "count",
            "encode",
            "endswith",
            "expandtabs",
            "find",
            "format",
            "format_map",
            "index",
            "isalnum",
            "isalpha",
            "isascii",
            "isdecimal",
            "isdigit",
            "isidentifier",
            "islower",
            "isnumeric",
            "isprintable",
            "isspace",
            "istitle",
            "isupper",
            "join",
            "ljust",
            "lower",
            "lstrip",
            "partition",
            "removeprefix",
            "removesuffix",
            "replace",
            "rfind",
            "rindex",
            "rjust",
            "rpartition",
            "rsplit",
            "rstrip",
            "split",
            "splitlines",
            "startswith",
            "strip",
            "swapcase",
            "title",
            "translate",
            "upper",
            "zfill",
        ],
        Type::List | Type::ListOf(_) => &[
            "append", "clear", "copy", "count", "extend", "index", "insert", "pop", "remove",
            "reverse", "sort",
        ],
        Type::Tuple | Type::TupleOf(_) | Type::TupleAll(_) => &["count", "index"],
        Type::Dict | Type::DictOf(_) => &[
            "clear",
            "copy",
            "get",
            "items",
            "keys",
            "pop",
            "popitem",
            "setdefault",
            "update",
            "values",
        ],
        Type::Set | Type::SetOf(_) => &[
            "add",
            "clear",
            "copy",
            "difference",
            "difference_update",
            "discard",
            "intersection",
            "intersection_update",
            "isdisjoint",
            "issubset",
            "issuperset",
            "pop",
            "remove",
            "symmetric_difference",
            "symmetric_difference_update",
            "union",
            "update",
        ],
        _ => return None,
    })
}

/// Expects an argument whose elements fit, when the argument is a list.
fn iterable(args: &[Type], item: Type) -> Vec<Type> {
    match args.first() {
        Some(Type::List | Type::ListOf(_)) => vec![Type::list_of(item)],
        _ => Vec::new(),
    }
}

fn string_method(name: &str) -> Option<Type> {
    Some(match name {
        "capitalize" | "casefold" | "center" | "expandtabs" | "format" | "format_map" | "join"
        | "ljust" | "lower" | "lstrip" | "removeprefix" | "removesuffix" | "replace" | "rjust"
        | "rstrip" | "strip" | "swapcase" | "title" | "translate" | "upper" | "zfill" => Type::Str,
        "count" | "find" | "index" | "rfind" | "rindex" => Type::Int,
        "endswith" | "isalnum" | "isalpha" | "isascii" | "isdecimal" | "isdigit"
        | "isidentifier" | "islower" | "isnumeric" | "isprintable" | "isspace" | "istitle"
        | "isupper" | "startswith" => Type::Bool,
        "rsplit" | "split" | "splitlines" => Type::list_of(Type::Str),
        "partition" | "rpartition" => Type::TupleOf(vec![Type::Str; 3]),
        "encode" => Type::Bytes,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unions_are_flat_and_distinct() {
        let optional = Type::union([Type::Int, Type::None]);
        let nested = Type::union([optional.clone(), Type::Int, Type::Str]);
        assert_eq!(nested.to_string(), "int | str | None");
        assert_eq!(optional.without_none(), Type::Int);
        assert_eq!(Type::union([Type::Int, Type::Any]), Type::Any);
        assert_eq!(Type::union([Type::Int, Type::Int]), Type::Int);
    }

    #[test]
    fn empty_collections_have_plain_names() {
        let empty = Type::list_of(Type::union([]));
        assert_eq!(empty.to_string(), "list");
        assert_eq!(empty.element(), Type::Any);
    }
}
