//! Register bytecode and its disassembler.
//!
//! Every instruction is eight bytes and names registers of the current frame.
//! Comparison jumps test a condition and skip the `Jump` that follows them when it holds.

use std::fmt::Write as _;
use std::sync::Arc;

pub use rsl_ast::{BinaryOp, ParamKind, UnaryOp};
use rsl_diagnostics::{SourceFile, Span};
pub use rsl_types::{Moment, Type};

/// Register index inside a frame.
pub type Reg = u16;

/// Marks an absent name index.
pub const NO_NAME: u16 = u16::MAX;

/// Constant pool entry.
#[derive(Clone, Debug, PartialEq)]
pub enum Constant {
    /// None.
    None,
    /// Boolean.
    Bool(bool),
    /// Integer.
    Int(i64),
    /// Integer outside the 64-bit range, as decimal text.
    BigInt(String),
    /// Float.
    Float(f64),
    /// String.
    String(String),
    /// Bytes.
    Bytes(Vec<u8>),
}

/// Bytecode instruction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    /// `r0 = r1`
    Move(Reg, Reg),
    /// `r0 = constants[1]`
    LoadConst(Reg, u16),
    /// `r0 = integer`
    LoadInt(Reg, i32),
    /// `r0 = globals[1]`. Holds a name index until the module is linked.
    LoadGlobal(Reg, u32),
    /// `globals[1] = r0`, unless the register is unset.
    StoreGlobal(Reg, u32),
    /// Fail with `NameError` when the register is unset.
    CheckLocal(Reg, u16),
    /// Wrap a register into a cell shared with closures.
    NewCell(Reg),
    /// `r0 = cell r1`
    LoadCell(Reg, Reg),
    /// `cell r0 = r1`
    StoreCell(Reg, Reg),
    /// `r0 = captured cell 1`
    LoadFree(Reg, u16),
    /// `captured cell 0 = r1`
    StoreFree(u16, Reg),
    /// `r0 = r1 + r2`
    Add(Reg, Reg, Reg),
    /// `r0 = r1 - r2`
    Sub(Reg, Reg, Reg),
    /// `r0 = r1 * r2`
    Mul(Reg, Reg, Reg),
    /// `r0 = r1 + integer`
    AddInt(Reg, Reg, i16),
    /// `r0 = r1 - integer`
    SubInt(Reg, Reg, i16),
    /// `r0 += r1`, extending lists and unshared strings in place.
    AddAssign(Reg, Reg),
    /// `r0 = r1 op r2` for the other operators.
    Binary(BinaryOp, Reg, Reg, Reg),
    /// `r0 = r1 op integer` for the other operators.
    BinaryInt(BinaryOp, Reg, Reg, i16),
    /// `r0 = r1 op constants[2]`
    BinaryConst(BinaryOp, Reg, Reg, u16),
    /// `r0 = op r1`
    Unary(UnaryOp, Reg, Reg),
    /// Continue at an absolute instruction.
    Jump(u32),
    /// Jump when the register is falsy.
    JumpIfFalse(Reg, u32),
    /// Jump when the register is truthy.
    JumpIfTrue(Reg, u32),
    /// Skip the next jump when `r0 < r1`.
    IfLt(Reg, Reg),
    /// Skip the next jump when `r0 <= r1`.
    IfLe(Reg, Reg),
    /// Skip the next jump when `r0 == r1`.
    IfEq(Reg, Reg),
    /// Skip the next jump when `r0 != r1`.
    IfNe(Reg, Reg),
    /// Skip the next jump when `r0 < integer`.
    IfLtInt(Reg, i16),
    /// Skip the next jump when `r0 <= integer`.
    IfLeInt(Reg, i16),
    /// Skip the next jump when `r0 > integer`.
    IfGtInt(Reg, i16),
    /// Skip the next jump when `r0 >= integer`.
    IfGeInt(Reg, i16),
    /// Skip the next jump when `r0 == integer`.
    IfEqInt(Reg, i16),
    /// Skip the next jump when `r0 != integer`.
    IfNeInt(Reg, i16),
    /// `r0 = [r1, ...]` with a count.
    MakeList(Reg, Reg, u16),
    /// `r0 = (r1, ...)` with a count.
    MakeTuple(Reg, Reg, u16),
    /// `r0 = {r1, ...}` with a count.
    MakeSet(Reg, Reg, u16),
    /// `r0 = {r1: r1+1, ...}` with a pair count.
    MakeDict(Reg, Reg, u16),
    /// Append `r1` to the list or set in `r0`.
    Append(Reg, Reg),
    /// `r0[r1] = r2` for a fresh dict.
    DictSet(Reg, Reg, Reg),
    /// Extend the list or dict in `r0` with `r1`, used to build call arguments.
    Extend(Reg, Reg),
    /// `r0 = r1[r2]`
    Index(Reg, Reg, Reg),
    /// `r0[r1] = r2`
    SetIndex(Reg, Reg, Reg),
    /// `del r0[r1]`
    DelIndex(Reg, Reg),
    /// `r0 = slice(r1, r1+1, r1+2)`
    MakeSlice(Reg, Reg),
    /// `r0 = r1.name`
    GetAttr(Reg, Reg, u16),
    /// `r0.name = r2`
    SetAttr(Reg, u16, Reg),
    /// `del r0.name`
    DelAttr(Reg, u16),
    /// `r0 = iter(r1)`
    GetIter(Reg, Reg),
    /// `r1 = next(r0)` and skip the next jump, unless the iterator is finished.
    ForIter(Reg, Reg),
    /// `r1 = next(r0)` and take the next jump, or skip it when the iterator is finished.
    ForNext(Reg, Reg),
    /// Unpack `r0` into `r1...` with an exact count.
    Unpack(Reg, Reg, u16),
    /// Unpack `r0` into `r1...`: the given number of items, a list of the middle, and the given
    /// number of last items.
    UnpackStar(Reg, Reg, u8, u8),
    /// Add the items of the iterable `r1` to the list or set in `r0`, for `*r1` in a display.
    Splat(Reg, Reg),
    /// `r0 = tuple(r1)` for a list.
    ToTuple(Reg, Reg),
    /// Add the entries of the mapping `r1` to the dict in `r0`, for `**r1` in a display.
    MergeDict(Reg, Reg),
    /// `r0 = r0(r0+1, ...)` with an argument count.
    Call(Reg, u16),
    /// `r0 = r0.name(r0+1, ...)` with an argument count.
    CallMethod(Reg, u16, u16),
    /// `r1 = r2.name(r1+1, ...)` with an argument count first. The receiver is a variable.
    CallMethodOn(u8, Reg, Reg, u16),
    /// Call with trailing keyword arguments: base, argument count, keyword name list.
    CallKeywords(Reg, u16, u16),
    /// `r0 = r0(*r0+1, **r0+2)`
    CallSpread(Reg),
    /// Return a register.
    Return(Reg),
    /// Return `None`.
    ReturnNone,
    /// `r0 = function 1` with defaults starting at `r2`.
    MakeFunction(Reg, u16, Reg),
    /// `r0 = class name 1` with bases starting at `r2`; the count follows in `Arity`.
    MakeClass(Reg, u16, Reg),
    /// Extra operand of the previous instruction.
    Arity(u16),
    /// Store `r2` as member `name` of the class in `r0`.
    SetMember(Reg, u16, Reg),
    /// Declares a field of class `r0`: name and type. The flag is set in the class body.
    DeclareField(bool, Reg, u16, u16),
    /// `r0 = super()` for the method receiver in `r1`.
    Super(Reg, Reg),
    /// Protect the following code; the exception lands in the register.
    PushHandler(Reg, u32),
    /// Leave the innermost protected region.
    PopHandler,
    /// Raise a register.
    Raise(Reg),
    /// Raise a caught exception again, keeping its origin.
    Reraise(Reg),
    /// Raise again outside an `except` block, which is an error.
    RaiseNothing,
    /// Raise `AssertionError` with the message in the register.
    RaiseAssert(Reg),
    /// Raise `AssertionError` with message `r0` and the values that the condition used: a count of
    /// pairs from `r0+1`, each a source text and its value. The flag marks `==`.
    AssertValues(bool, Reg, u16),
    /// `r0 = exception r1 matches r2`
    MatchException(Reg, Reg, Reg),
    /// Check a register against `types[1]`.
    Cast(Reg, u16),
    /// `r0 = import name`
    Import(Reg, u16),
    /// `r0 = from module 1 import name 2`
    ImportFrom(Reg, u16, u16),
    /// `r0 = format(r1, constants[2])`, through `repr` when the flag is set.
    Format(bool, Reg, Reg, u16),
    /// Join the text of values starting at `r1` with a count.
    Concat(Reg, Reg, u16),
    /// `r0 =` the exception being handled, or the place of the caller when the flag is set.
    Context(Reg, bool),
    /// `r0 = await r1`
    Await(Reg, Reg),
    /// Fail when the unused result `r0` still has to be awaited.
    CheckAwaited(Reg),
    /// Print a REPL result unless it is `None`.
    Echo(Reg),
}

/// Parameter of a compiled function.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParamInfo {
    /// Name.
    pub name: String,
    /// How the parameter receives arguments.
    pub kind: ParamKind,
    /// Type checked on every call, `Any` when not annotated.
    pub ty: Type,
    /// Position among the stored defaults.
    pub default: Option<u16>,
}

/// Where a closure finds a captured cell when it is created.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Capture {
    /// Cell register of the enclosing frame.
    Local(Reg),
    /// Captured cell of the enclosing function.
    Free(u16),
}

/// Compiled function or module body.
#[derive(Clone, Debug)]
pub struct Chunk {
    /// Function or module name.
    pub name: String,
    /// Instructions.
    pub code: Vec<Op>,
    /// Source span of each instruction.
    pub spans: Vec<Span>,
    /// Constants.
    pub constants: Vec<Constant>,
    /// Global, attribute, module, and class names.
    pub names: Vec<String>,
    /// Types used by casts.
    pub types: Vec<Type>,
    /// Keyword name lists used by calls.
    pub keywords: Vec<Vec<String>>,
    /// Nested functions.
    pub functions: Vec<Arc<Self>>,
    /// Cells captured from the enclosing function.
    pub captures: Vec<Capture>,
    /// Parameters, which occupy the first registers.
    pub params: Vec<ParamInfo>,
    /// Declared type of the result.
    pub returns: Option<Type>,
    /// Registers of parameters and local variables. Temporaries follow them.
    pub locals: u16,
    /// Number of registers in a frame.
    pub registers: u16,
    /// `async def` function.
    pub is_async: bool,
    /// Code of `except` and `finally` blocks, inner blocks first.
    pub handled: Vec<Handled>,
    /// Source file, used for error locations.
    pub source: Arc<SourceFile>,
}

/// Code that runs while an exception is being handled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Handled {
    /// First instruction.
    pub start: u32,
    /// Instruction after the last one.
    pub end: u32,
    /// Register of the exception.
    pub register: Reg,
}

impl Handled {
    /// Returns true when the instruction before `next` belongs to this code.
    #[must_use]
    pub const fn covers(&self, next: u32) -> bool {
        self.start < next && next <= self.end
    }
}

impl Chunk {
    /// Creates an empty chunk.
    #[must_use]
    pub fn new(name: impl Into<String>, source: Arc<SourceFile>) -> Self {
        Self {
            name: name.into(),
            code: Vec::new(),
            spans: Vec::new(),
            constants: Vec::new(),
            names: Vec::new(),
            types: Vec::new(),
            keywords: Vec::new(),
            functions: Vec::new(),
            captures: Vec::new(),
            params: Vec::new(),
            returns: None,
            locals: 0,
            registers: 0,
            is_async: false,
            handled: Vec::new(),
            source,
        }
    }
}

/// Disassembles a module body and its functions.
#[must_use]
pub fn disassemble(chunk: &Chunk) -> String {
    let mut out = format!("== {} ==\n", chunk.name);
    for (offset, op) in chunk.code.iter().enumerate() {
        let _ = writeln!(out, "{offset:04} {}", describe(chunk, *op));
    }
    for function in &chunk.functions {
        out.push('\n');
        out.push_str(&disassemble(function));
    }
    out
}

fn describe(chunk: &Chunk, op: Op) -> String {
    let text = format!("{op:?}");
    let (name, operands) = text.split_once('(').unwrap_or((&text, ""));
    let operands = operands.trim_end_matches(')').replace(',', "");
    let name_at = |index: u16| chunk.names.get(usize::from(index)).cloned();
    let note = match op {
        Op::LoadConst(_, index) | Op::BinaryConst(_, _, _, index) => {
            chunk.constants.get(usize::from(index)).map(constant_text)
        }
        Op::LoadGlobal(_, index) | Op::StoreGlobal(_, index) => {
            chunk.names.get(index as usize).cloned()
        }
        Op::GetAttr(_, _, index)
        | Op::SetAttr(_, index, _)
        | Op::SetMember(_, index, _)
        | Op::DeclareField(_, _, index, _)
        | Op::DelAttr(_, index)
        | Op::CallMethod(_, index, _)
        | Op::CallMethodOn(_, _, _, index)
        | Op::CheckLocal(_, index)
        | Op::MakeClass(_, index, _)
        | Op::Import(_, index)
        | Op::ImportFrom(_, _, index) => name_at(index),
        Op::MakeFunction(_, index, _) => chunk
            .functions
            .get(usize::from(index))
            .map(|function| function.name.clone()),
        Op::Cast(_, index) => chunk.types.get(usize::from(index)).map(ToString::to_string),
        Op::CallKeywords(_, _, index) => chunk
            .keywords
            .get(usize::from(index))
            .map(|names| names.join(" ")),
        _ => None,
    };
    let mut line = name.to_string();
    if !operands.is_empty() {
        line.push(' ');
        line.push_str(&operands);
    }
    if let Some(note) = note {
        let _ = write!(line, " ; {note}");
    }
    line
}

fn constant_text(constant: &Constant) -> String {
    match constant {
        Constant::None => "None".to_string(),
        Constant::Bool(true) => "True".to_string(),
        Constant::Bool(false) => "False".to_string(),
        Constant::Int(value) => value.to_string(),
        Constant::BigInt(value) => value.clone(),
        Constant::Float(value) => value.to_string(),
        Constant::String(value) => format!("{value:?}"),
        Constant::Bytes(value) => format!("b\"{}\"", value.escape_ascii()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instructions_stay_compact() {
        assert_eq!(size_of::<Op>(), 8);
    }
}
