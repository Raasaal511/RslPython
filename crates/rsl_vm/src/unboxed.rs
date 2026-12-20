//! Fast execution of functions that only work with integers.
//!
//! An analysis proves which functions qualify: every register holds an integer, a bool, or a
//! global function when it is read, and nothing in the function has a side effect. Such a
//! function runs on plain `i64` registers. Whenever the proof is not enough, for example when
//! a result needs more than 64 bits, execution stops and the caller runs the same call again in
//! the general loop. That is safe precisely because there were no side effects.

use std::cell::Cell;

use rsl_bytecode::{BinaryOp, Constant, Op, ParamKind, Type, UnaryOp};

use crate::value::{Code, Value};

/// Larger functions are not analyzed.
const MAX_CODE: usize = 1000;
const MAX_REGISTERS: usize = 100;
/// Deeper recursion continues in the general loop, whose frames live on the heap.
const MAX_DEPTH: usize = 1000;

/// What is known about a function.
#[derive(Clone, Debug, Default)]
pub enum Plan {
    /// Not analyzed yet.
    #[default]
    Unknown,
    /// The function must use the general loop.
    General,
    /// The function may run on integers. Holds the kind returned by each `Return`.
    Integers(Box<[Kind]>),
}

/// Kind of value in a register.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kind {
    /// Unset, or different on different paths.
    #[default]
    Unknown,
    /// Integer.
    Int,
    /// Bool, stored as zero or one.
    Bool,
    /// `None`.
    None,
    /// Slot of a global that should hold a function.
    Function,
}

/// Analyzes a function.
pub fn plan(code: &Code) -> Plan {
    analyze(code).map_or(Plan::General, Plan::Integers)
}

fn analyze(code: &Code) -> Option<Box<[Kind]>> {
    let chunk = &code.linked.chunk;
    let ops = &code.ops;
    let simple = chunk
        .params
        .iter()
        .all(|param| param.kind == ParamKind::Normal && matches!(param.ty, Type::Any | Type::Int));
    if !simple
        || chunk.is_async
        || !chunk.captures.is_empty()
        || ops.len() > MAX_CODE
        || code.registers > MAX_REGISTERS
    {
        return None;
    }
    let mut entry = vec![Kind::Unknown; code.registers];
    entry[..code.arity].fill(Kind::Int);
    let mut states: Vec<Option<Vec<Kind>>> = vec![None; ops.len()];
    let mut returns = vec![Kind::Unknown; ops.len()];
    states[0] = Some(entry);
    let mut pending = vec![0];
    while let Some(ip) = pending.pop() {
        let mut state = states[ip].clone()?;
        let mut next = [Some(ip + 1), None];
        let read = |reg: u16| state[usize::from(reg)];
        let number = |reg: u16| matches!(read(reg), Kind::Int | Kind::Bool).then_some(());
        let mut write = None;
        match ops[ip] {
            Op::Move(dst, src) => write = Some((dst, read(src))),
            Op::LoadInt(dst, _) => write = Some((dst, Kind::Int)),
            Op::LoadConst(dst, index) => {
                let kind = match chunk.constants.get(usize::from(index))? {
                    Constant::Int(_) => Kind::Int,
                    Constant::Bool(_) => Kind::Bool,
                    Constant::None => Kind::None,
                    _ => return None,
                };
                write = Some((dst, kind));
            }
            Op::LoadGlobal(dst, _) => write = Some((dst, Kind::Function)),
            Op::Add(dst, a, b) | Op::Sub(dst, a, b) | Op::Mul(dst, a, b) => {
                number(a)?;
                number(b)?;
                write = Some((dst, Kind::Int));
            }
            Op::AddInt(dst, a, _) | Op::SubInt(dst, a, _) => {
                number(a)?;
                write = Some((dst, Kind::Int));
            }
            Op::AddAssign(dst, src) => {
                number(dst)?;
                number(src)?;
                write = Some((dst, Kind::Int));
            }
            Op::Binary(op, dst, a, b) => {
                number(a)?;
                number(b)?;
                let kind = match op {
                    BinaryOp::FloorDiv | BinaryOp::Mod => Kind::Int,
                    BinaryOp::BitAnd | BinaryOp::BitOr | BinaryOp::BitXor
                        if read(a) == Kind::Int && read(b) == Kind::Int =>
                    {
                        Kind::Int
                    }
                    BinaryOp::Eq
                    | BinaryOp::NotEq
                    | BinaryOp::Lt
                    | BinaryOp::LtEq
                    | BinaryOp::Gt
                    | BinaryOp::GtEq => Kind::Bool,
                    _ => return None,
                };
                write = Some((dst, kind));
            }
            Op::BinaryInt(op, dst, a, _) => {
                number(a)?;
                let kind = match op {
                    BinaryOp::Mul | BinaryOp::FloorDiv | BinaryOp::Mod => Kind::Int,
                    BinaryOp::BitAnd | BinaryOp::BitOr | BinaryOp::BitXor => {
                        (read(a) == Kind::Int).then_some(Kind::Int)?
                    }
                    _ => return None,
                };
                write = Some((dst, kind));
            }
            Op::Unary(op, dst, a) => {
                number(a)?;
                let kind = match op {
                    UnaryOp::Not => Kind::Bool,
                    UnaryOp::Minus => Kind::Int,
                    _ => return None,
                };
                write = Some((dst, kind));
            }
            Op::Jump(target) => next = [Some(target as usize), None],
            Op::JumpIfFalse(src, target) | Op::JumpIfTrue(src, target) => {
                number(src)?;
                next[1] = Some(target as usize);
            }
            Op::IfLt(a, b) | Op::IfLe(a, b) | Op::IfEq(a, b) | Op::IfNe(a, b) => {
                number(a)?;
                number(b)?;
                next[1] = Some(ip + 2);
            }
            Op::IfLtInt(a, _)
            | Op::IfLeInt(a, _)
            | Op::IfGtInt(a, _)
            | Op::IfGeInt(a, _)
            | Op::IfEqInt(a, _)
            | Op::IfNeInt(a, _) => {
                number(a)?;
                next[1] = Some(ip + 2);
            }
            Op::Cast(src, index) => {
                let wanted = match chunk.types.get(usize::from(index))? {
                    Type::Int => Kind::Int,
                    Type::Bool => Kind::Bool,
                    _ => return None,
                };
                if read(src) != wanted {
                    return None;
                }
            }
            Op::CheckLocal(src, _) => {
                if read(src) == Kind::Unknown {
                    return None;
                }
            }
            Op::Call(start, count) => {
                let args = start + 1..=start + count;
                if read(start) != Kind::Function
                    || args.into_iter().any(|arg| read(arg) != Kind::Int)
                {
                    return None;
                }
                write = Some((start, Kind::Int));
            }
            Op::Return(src) => {
                returns[ip] = read(src);
                if matches!(returns[ip], Kind::Unknown | Kind::Function) {
                    return None;
                }
                next = [None, None];
            }
            Op::ReturnNone => {
                returns[ip] = Kind::None;
                next = [None, None];
            }
            _ => return None,
        }
        if let Some((dst, kind)) = write {
            state[usize::from(dst)] = kind;
        }
        for target in next.into_iter().flatten() {
            let Some(known) = states.get_mut(target)? else {
                states[target] = Some(state.clone());
                pending.push(target);
                continue;
            };
            let mut changed = false;
            for (known, new) in known.iter_mut().zip(&state) {
                if *known != *new && *known != Kind::Unknown {
                    *known = Kind::Unknown;
                    changed = true;
                }
            }
            if changed {
                pending.push(target);
            }
        }
    }
    Some(returns.into_boxed_slice())
}

/// Runs a call whose arguments are all integers. `None` asks for the general loop.
pub fn call(globals: &[Value], code: &Code, args: &[Value], stack: &mut Vec<i64>) -> Option<Value> {
    if matches!(*code.plan.borrow(), Plan::Unknown) {
        let found = plan(code);
        *code.plan.borrow_mut() = found;
    }
    let plan = code.plan.try_borrow().ok()?;
    let Plan::Integers(returns) = &*plan else {
        return None;
    };
    stack.resize(stack.len().max(code.registers), 0);
    for (slot, arg) in stack.iter_mut().zip(args) {
        let Value::Int(arg) = arg else {
            return None;
        };
        *slot = *arg;
    }
    let depth = Cell::new(0);
    let result = run(globals, code, returns, stack, 0, &depth);
    if result.is_none() {
        // The proof did not hold, so later calls should not try again.
        drop(plan);
        *code.plan.borrow_mut() = Plan::General;
        return None;
    }
    result.map(|(value, kind)| match kind {
        Kind::Bool => Value::Bool(value != 0),
        Kind::None => Value::None,
        _ => Value::Int(value),
    })
}

fn run(
    globals: &[Value],
    code: &Code,
    returns: &[Kind],
    stack: &mut Vec<i64>,
    base: usize,
    depth: &Cell<usize>,
) -> Option<(i64, Kind)> {
    let ops = &*code.ops;
    let end = base + code.registers;
    let mut ip = 0;
    'window: loop {
        let regs = &mut stack[base..end];
        macro_rules! reg {
            ($index:expr) => {
                regs[$index as usize]
            };
        }
        macro_rules! branch {
            ($holds:expr) => {
                if $holds {
                    ip += 1;
                } else if let Op::Jump(target) = ops[ip] {
                    ip = target as usize;
                }
            };
        }
        loop {
            let op = ops[ip];
            ip += 1;
            match op {
                Op::Move(dst, src) => reg!(dst) = reg!(src),
                Op::LoadInt(dst, value) => reg!(dst) = i64::from(value),
                Op::LoadConst(dst, index) => {
                    reg!(dst) = match &code.constants[usize::from(index)] {
                        Value::Int(value) => *value,
                        Value::Bool(value) => i64::from(*value),
                        _ => 0,
                    };
                }
                Op::LoadGlobal(dst, slot) => reg!(dst) = i64::from(slot),
                Op::Add(dst, a, b) => reg!(dst) = reg!(a).checked_add(reg!(b))?,
                Op::Sub(dst, a, b) => reg!(dst) = reg!(a).checked_sub(reg!(b))?,
                Op::Mul(dst, a, b) => reg!(dst) = reg!(a).checked_mul(reg!(b))?,
                Op::AddInt(dst, a, b) => reg!(dst) = reg!(a).checked_add(i64::from(b))?,
                Op::SubInt(dst, a, b) => reg!(dst) = reg!(a).checked_sub(i64::from(b))?,
                Op::AddAssign(dst, src) => reg!(dst) = reg!(dst).checked_add(reg!(src))?,
                Op::Binary(op, dst, a, b) => reg!(dst) = binary(op, reg!(a), reg!(b))?,
                Op::BinaryInt(op, dst, a, b) => {
                    reg!(dst) = binary(op, reg!(a), i64::from(b))?;
                }
                Op::Unary(UnaryOp::Not, dst, a) => reg!(dst) = i64::from(reg!(a) == 0),
                Op::Unary(_, dst, a) => reg!(dst) = reg!(a).checked_neg()?,
                Op::Jump(target) => ip = target as usize,
                Op::JumpIfFalse(src, target) => {
                    if reg!(src) == 0 {
                        ip = target as usize;
                    }
                }
                Op::JumpIfTrue(src, target) => {
                    if reg!(src) != 0 {
                        ip = target as usize;
                    }
                }
                Op::IfLt(a, b) => branch!(reg!(a) < reg!(b)),
                Op::IfLe(a, b) => branch!(reg!(a) <= reg!(b)),
                Op::IfEq(a, b) => branch!(reg!(a) == reg!(b)),
                Op::IfNe(a, b) => branch!(reg!(a) != reg!(b)),
                Op::IfLtInt(a, b) => branch!(reg!(a) < i64::from(b)),
                Op::IfLeInt(a, b) => branch!(reg!(a) <= i64::from(b)),
                Op::IfGtInt(a, b) => branch!(reg!(a) > i64::from(b)),
                Op::IfGeInt(a, b) => branch!(reg!(a) >= i64::from(b)),
                Op::IfEqInt(a, b) => branch!(reg!(a) == i64::from(b)),
                Op::IfNeInt(a, b) => branch!(reg!(a) != i64::from(b)),
                Op::Cast(..) | Op::CheckLocal(..) => {}
                Op::Call(start, count) => {
                    let slot = usize::try_from(reg!(start)).ok()?;
                    let Some(Value::Function(callee)) = globals.get(slot) else {
                        return None;
                    };
                    let callee = &*callee.code;
                    if callee.arity != usize::from(count) || depth.get() >= MAX_DEPTH {
                        return None;
                    }
                    if matches!(*callee.plan.try_borrow().ok()?, Plan::Unknown) {
                        let found = plan(callee);
                        *callee.plan.try_borrow_mut().ok()? = found;
                    }
                    let plan = callee.plan.try_borrow().ok()?;
                    let Plan::Integers(returns) = &*plan else {
                        return None;
                    };
                    let target = base + usize::from(start);
                    let needed = target + 1 + callee.registers;
                    if stack.len() < needed {
                        stack.resize(needed * 2, 0);
                    }
                    depth.set(depth.get() + 1);
                    let (value, kind) = run(globals, callee, returns, stack, target + 1, depth)?;
                    depth.set(depth.get() - 1);
                    if kind != Kind::Int {
                        return None;
                    }
                    stack[target] = value;
                    continue 'window;
                }
                Op::Return(src) => return Some((reg!(src), returns[ip - 1])),
                Op::ReturnNone => return Some((0, Kind::None)),
                _ => return None,
            }
        }
    }
}

fn binary(op: BinaryOp, a: i64, b: i64) -> Option<i64> {
    Some(match op {
        BinaryOp::FloorDiv => {
            let quotient = a.checked_div(b)?;
            quotient - i64::from(a % b != 0 && (a < 0) != (b < 0))
        }
        BinaryOp::Mod => {
            let remainder = a.checked_rem(b)?;
            if remainder != 0 && (remainder < 0) != (b < 0) {
                remainder + b
            } else {
                remainder
            }
        }
        BinaryOp::Mul => a.checked_mul(b)?,
        BinaryOp::BitAnd => a & b,
        BinaryOp::BitOr => a | b,
        BinaryOp::BitXor => a ^ b,
        BinaryOp::Eq => i64::from(a == b),
        BinaryOp::NotEq => i64::from(a != b),
        BinaryOp::Lt => i64::from(a < b),
        BinaryOp::LtEq => i64::from(a <= b),
        BinaryOp::Gt => i64::from(a > b),
        BinaryOp::GtEq => i64::from(a >= b),
        _ => return None,
    })
}
