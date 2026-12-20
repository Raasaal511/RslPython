//! What the checker knows about `bytes` and the types of the module `datetime`.

use std::fmt;

use rsl_ast::BinaryOp;

use crate::Type;
use crate::ty::MethodSig;

/// Kind of a value of the modules `datetime` and `zoneinfo`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Moment {
    /// Date and time, with or without a time zone.
    DateTime,
    /// Date.
    Date,
    /// Time of a day.
    Time,
    /// Difference between two moments.
    Delta,
    /// Time zone with a fixed offset.
    Zone,
    /// Time zone of a region.
    ZoneInfo,
}

impl Moment {
    /// Every kind.
    pub const ALL: [Self; 6] = [
        Self::DateTime,
        Self::Date,
        Self::Time,
        Self::Delta,
        Self::Zone,
        Self::ZoneInfo,
    ];

    /// Name of the type.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::DateTime => "datetime",
            Self::Date => "date",
            Self::Time => "time",
            Self::Delta => "timedelta",
            Self::Zone => "timezone",
            Self::ZoneInfo => "ZoneInfo",
        }
    }

    /// Module that has the type.
    #[must_use]
    pub const fn module(self) -> &'static str {
        match self {
            Self::ZoneInfo => "zoneinfo",
            _ => "datetime",
        }
    }
}

impl fmt::Display for Moment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Type of a field or a method result. `None` means that nothing is known.
type Known = Option<Type>;

const DATETIME: Known = Some(Type::Moment(Moment::DateTime));
const DATE: Known = Some(Type::Moment(Moment::Date));
const TIME: Known = Some(Type::Moment(Moment::Time));
const DELTA: Known = Some(Type::Moment(Moment::Delta));
const ZONE: Known = Some(Type::Moment(Moment::Zone));
const INT: Known = Some(Type::Int);
const FLOAT: Known = Some(Type::Float);
const STR: Known = Some(Type::Str);
const BYTES: Known = Some(Type::Bytes);
const BOOL: Known = Some(Type::Bool);

/// Names of a type with what they give.
pub type Names = &'static [(&'static str, Option<Type>)];

/// Methods of `bytes` and of the types of `datetime`.
#[must_use]
pub const fn methods(ty: &Type) -> Option<Names> {
    Some(match ty {
        Type::Bytes => &[
            ("capitalize", BYTES),
            ("center", BYTES),
            ("count", INT),
            ("decode", STR),
            ("endswith", BOOL),
            ("expandtabs", BYTES),
            ("find", INT),
            ("hex", STR),
            ("index", INT),
            ("isalnum", BOOL),
            ("isalpha", BOOL),
            ("isascii", BOOL),
            ("isdigit", BOOL),
            ("islower", BOOL),
            ("isspace", BOOL),
            ("istitle", BOOL),
            ("isupper", BOOL),
            ("join", BYTES),
            ("ljust", BYTES),
            ("lower", BYTES),
            ("lstrip", BYTES),
            ("partition", None),
            ("removeprefix", BYTES),
            ("removesuffix", BYTES),
            ("replace", BYTES),
            ("rfind", INT),
            ("rindex", INT),
            ("rjust", BYTES),
            ("rpartition", None),
            ("rsplit", None),
            ("rstrip", BYTES),
            ("split", None),
            ("splitlines", None),
            ("startswith", BOOL),
            ("strip", BYTES),
            ("swapcase", BYTES),
            ("title", BYTES),
            ("translate", BYTES),
            ("upper", BYTES),
            ("zfill", BYTES),
        ],
        Type::Moment(Moment::DateTime) => &[
            ("astimezone", DATETIME),
            ("date", DATE),
            ("isocalendar", None),
            ("isoformat", STR),
            ("isoweekday", INT),
            ("replace", DATETIME),
            ("strftime", STR),
            ("time", TIME),
            ("timestamp", FLOAT),
            ("toordinal", INT),
            ("tzname", None),
            ("utcoffset", None),
            ("weekday", INT),
        ],
        Type::Moment(Moment::Date) => &[
            ("isocalendar", None),
            ("isoformat", STR),
            ("isoweekday", INT),
            ("replace", DATE),
            ("strftime", STR),
            ("toordinal", INT),
            ("weekday", INT),
        ],
        Type::Moment(Moment::Time) => &[("isoformat", STR), ("replace", TIME), ("strftime", STR)],
        Type::Moment(Moment::Delta) => &[("total_seconds", FLOAT)],
        Type::Moment(Moment::Zone | Moment::ZoneInfo) => &[],
        _ => return None,
    })
}

/// Fields of the types of `datetime`.
#[must_use]
pub const fn fields(kind: Moment) -> Names {
    match kind {
        Moment::DateTime => &[
            ("day", INT),
            ("fold", INT),
            ("hour", INT),
            ("microsecond", INT),
            ("minute", INT),
            ("month", INT),
            ("second", INT),
            ("tzinfo", None),
            ("year", INT),
        ],
        Moment::Date => &[("day", INT), ("month", INT), ("year", INT)],
        Moment::Time => &[
            ("hour", INT),
            ("microsecond", INT),
            ("minute", INT),
            ("second", INT),
        ],
        Moment::Delta => &[("days", INT), ("microseconds", INT), ("seconds", INT)],
        Moment::Zone => &[],
        Moment::ZoneInfo => &[("key", STR)],
    }
}

/// Names that the type itself has, such as `datetime.now`.
#[must_use]
pub const fn statics(ty: &Type) -> Names {
    match ty {
        Type::Bytes => &[("fromhex", BYTES)],
        Type::Moment(Moment::DateTime) => &[
            ("combine", DATETIME),
            ("fromisoformat", DATETIME),
            ("fromtimestamp", DATETIME),
            ("max", DATETIME),
            ("min", DATETIME),
            ("now", DATETIME),
            ("strptime", DATETIME),
            ("today", DATETIME),
            ("utcfromtimestamp", None),
            ("utcnow", None),
        ],
        Type::Moment(Moment::Date) => &[
            ("fromisoformat", DATE),
            ("fromordinal", DATE),
            ("fromtimestamp", DATE),
            ("max", DATE),
            ("min", DATE),
            ("today", DATE),
        ],
        Type::Moment(Moment::Time) => &[("fromisoformat", TIME), ("max", TIME), ("min", TIME)],
        Type::Moment(Moment::Delta) => &[("max", DELTA), ("min", DELTA)],
        Type::Moment(Moment::Zone) => &[("utc", ZONE)],
        _ => &[],
    }
}

/// Finds what a name gives. The outer `None` means that the type has no such name.
pub fn find(names: Names, name: &str) -> Option<Type> {
    let found = names.iter().find(|(known, _)| *known == name);
    found.map(|(_, ty)| ty.clone().unwrap_or(Type::Any))
}

/// Describes a call of a method.
pub fn method(target: &Type, name: &str) -> Option<MethodSig> {
    let returns = match (target, name) {
        (Type::Bytes, "split") => Type::list_of(Type::Bytes),
        (Type::Bytes, "partition") => Type::TupleOf(vec![Type::Bytes; 3]),
        (_, "isocalendar") => Type::TupleOf(vec![Type::Int; 3]),
        _ => find(methods(target)?, name)?,
    };
    Some(MethodSig {
        params: Vec::new(),
        returns,
    })
}

/// Result of an operator, when one side is `bytes` or comes from `datetime`.
pub const fn binary(left: &Type, op: BinaryOp, right: &Type) -> Option<Type> {
    use Moment::{Date, DateTime, Delta};
    Some(match (left, op, right) {
        (Type::Bytes, BinaryOp::Add, Type::Bytes)
        | (Type::Bytes, BinaryOp::Mul, Type::Int)
        | (Type::Int, BinaryOp::Mul, Type::Bytes) => Type::Bytes,
        (
            Type::Moment(kind @ (DateTime | Date | Delta)),
            BinaryOp::Add | BinaryOp::Sub,
            Type::Moment(Delta),
        )
        | (Type::Moment(Delta), BinaryOp::Add, Type::Moment(kind @ (DateTime | Date))) => {
            Type::Moment(*kind)
        }
        (Type::Moment(DateTime), BinaryOp::Sub, Type::Moment(DateTime))
        | (Type::Moment(Date), BinaryOp::Sub, Type::Moment(Date))
        | (Type::Moment(Delta), BinaryOp::Mul | BinaryOp::Div, Type::Int | Type::Float)
        | (Type::Moment(Delta), BinaryOp::FloorDiv, Type::Int)
        | (Type::Int | Type::Float, BinaryOp::Mul, Type::Moment(Delta))
        | (Type::Moment(Delta), BinaryOp::Mod, Type::Moment(Delta)) => Type::Moment(Delta),
        (Type::Moment(Delta), BinaryOp::Div, Type::Moment(Delta)) => Type::Float,
        (Type::Moment(Delta), BinaryOp::FloorDiv, Type::Moment(Delta)) => Type::Int,
        _ => return None,
    })
}
