//! The fast lane: frequent instructions on common types, calls, and returns.
//!
//! `Vm::quick` runs a fiber until it meets a jump, call, or return that it does not handle.
//! Such an instruction has changed nothing yet, so `Vm::run` can run it from the start.
//! Instructions that only touch registers never stop the fast lane: `Vm::step` finishes them.
//!
//! The function stays small on purpose. Its whole state then fits into processor registers,
//! which matters more for speed than any single instruction. Numbers are written straight into
//! their slots, because a `Value` assembled in memory first costs several times more.

use std::rc::Rc;

use rsl_bytecode::{BinaryOp, Op};

use crate::builtins;
use crate::error::Result;
use crate::interp::{Fiber, Vm, check_params, place, put, put_int};
use crate::unboxed::{self, Plan};
use crate::value::{Found, Iter, Value};

/// Integers up to this size convert to floats exactly.
const EXACT: u64 = 1 << 53;

/// Result of an operator on numbers.
enum Number {
    Int(i64),
    Float(f64),
}

impl Vm {
    /// Runs the innermost call of a fiber until an instruction needs `Vm::run`.
    #[inline(never)]
    #[allow(clippy::needless_continue)] // `general!` is also used where the loop goes on.
    pub fn quick(&mut self, fiber: &mut Fiber) -> Result<()> {
        'frame: loop {
            let current = fiber.frames.len() - 1;
            let frame = fiber.frames[current];
            let function = &fiber.functions[current];
            let base = frame.base as usize;
            let mut ip = frame.ip as usize;
            let code = &*function.code;
            let ops = &*code.ops;
            let regs = &mut fiber.registers[base..base + code.registers];
            /// Register operand.
            macro_rules! reg {
                ($index:expr) => {
                    regs[$index as usize]
                };
            }
            /// Gives the instruction to `Vm::run`.
            macro_rules! leave {
                () => {{
                    fiber.frames[current].ip = ip as u32;
                    return Ok(());
                }};
            }
            /// Unwraps a result or raises at the current instruction.
            macro_rules! attempt {
                ($result:expr) => {
                    match $result {
                        Ok(value) => value,
                        Err(error) => {
                            fiber.frames[current].ip = ip as u32 + 1;
                            return Err(error);
                        }
                    }
                };
            }
            /// Runs the instruction on the general path.
            macro_rules! general {
                () => {{
                    attempt!(self.step(ops[ip], function, regs, ip + 1));
                    ip += 1;
                    continue;
                }};
            }
            /// Calls a function whose arguments already sit in registers.
            macro_rules! enter {
                ($function:expr, $start:expr, $target:expr) => {{
                    fiber.frames[current].ip = ip as u32 + 1;
                    fiber.push($function, base + $start, base + $target)?;
                    continue 'frame;
                }};
            }
            /// Arithmetic that falls back when an integer result needs more than 64 bits.
            macro_rules! arithmetic {
            ($dst:expr, $a:expr, $b:expr, $checked:ident, $sign:tt) => {{
                let value = match (&reg!($a), &reg!($b)) {
                    (Value::Int(a), Value::Int(b)) => {
                        let Some(value) = a.$checked(*b) else {
                            general!();
                        };
                        put_int(&mut reg!($dst), value);
                        ip += 1;
                        continue;
                    }
                    (Value::Float(a), Value::Float(b)) => a $sign b,
                    (Value::Int(a), Value::Float(b)) => *a as f64 $sign b,
                    (Value::Float(a), Value::Int(b)) => a $sign *b as f64,
                    _ => general!(),
                };
                put_float(&mut reg!($dst), value);
                ip += 1;
            }};
        }
            macro_rules! arithmetic_int {
                ($dst:expr, $a:expr, $b:expr, $checked:ident) => {{
                    let Value::Int(a) = reg!($a) else {
                        general!();
                    };
                    let Some(value) = a.$checked(i64::from($b)) else {
                        general!();
                    };
                    put_int(&mut reg!($dst), value);
                    ip += 1;
                }};
            }
            macro_rules! binary {
                ($kind:expr, $dst:expr, $result:expr) => {{
                    match $result {
                        Some(Number::Int(value)) => put_int(&mut reg!($dst), value),
                        Some(Number::Float(value)) => put_float(&mut reg!($dst), value),
                        None => general!(),
                    }
                    ip += 1;
                }};
            }
            /// Continues at the jump that follows the instruction, or behind it.
            macro_rules! jump_next {
                ($taken:expr) => {
                    if !$taken {
                        ip += 2;
                    } else if let Some(Op::Jump(target)) = ops.get(ip + 1) {
                        ip = *target as usize;
                    } else {
                        leave!();
                    }
                };
            }
            macro_rules! compare {
            ($a:expr, $b:expr, $sign:tt) => {{
                let holds = match (&reg!($a), &reg!($b)) {
                    (Value::Int(a), Value::Int(b)) => a $sign b,
                    (Value::Float(a), Value::Float(b)) => a $sign b,
                    _ => leave!(),
                };
                jump_next!(!holds);
            }};
        }
            macro_rules! compare_int {
            ($a:expr, $b:expr, $sign:tt) => {{
                let Value::Int(a) = reg!($a) else {
                    leave!();
                };
                jump_next!(!(a $sign i64::from($b)));
            }};
        }
            macro_rules! jump_if {
                ($src:expr, $target:expr, $when:expr) => {{
                    let truth = match &reg!($src) {
                        Value::Bool(value) => *value,
                        Value::Int(value) => *value != 0,
                        Value::None => false,
                        _ => leave!(),
                    };
                    ip = if truth == $when {
                        $target as usize
                    } else {
                        ip + 1
                    };
                }};
            }
            /// Takes the next item and continues at the jump when their presence equals `$when`.
            macro_rules! advance {
                ($iterator:expr, $dst:expr, $when:expr) => {{
                    let Value::Iter(iterator) = &reg!($iterator) else {
                        leave!();
                    };
                    let Ok(mut iterator) = iterator.try_borrow_mut() else {
                        leave!();
                    };
                    let found = match &mut *iterator {
                        Iter::Range {
                            next,
                            remaining,
                            step,
                        } => {
                            let found = *remaining > 0;
                            if found {
                                let value = *next;
                                *remaining -= 1;
                                *next = next.wrapping_add(*step);
                                drop(iterator);
                                put_int(&mut reg!($dst), value);
                            }
                            found
                        }
                        Iter::List(items, index) => {
                            let items = items.borrow();
                            match items.get(*index) {
                                Some(Value::Int(value)) => {
                                    let value = *value;
                                    *index += 1;
                                    drop(items);
                                    drop(iterator);
                                    put_int(&mut reg!($dst), value);
                                    true
                                }
                                Some(value) => {
                                    let value = value.clone();
                                    *index += 1;
                                    drop(items);
                                    drop(iterator);
                                    reg!($dst) = value;
                                    true
                                }
                                None => false,
                            }
                        }
                        _ => leave!(),
                    };
                    jump_next!(found == $when);
                }};
            }

            loop {
                let Some(op) = ops.get(ip) else {
                    leave!();
                };
                match *op {
                    Op::Move(dst, src) => {
                        match reg!(src) {
                            Value::Int(value) => put_int(&mut reg!(dst), value),
                            _ => copy(regs, dst.into(), src.into()),
                        }
                        ip += 1;
                    }
                    Op::LoadInt(dst, value) => {
                        put_int(&mut reg!(dst), i64::from(value));
                        ip += 1;
                    }
                    Op::LoadConst(dst, index) => {
                        share(&mut reg!(dst), &code.constants[usize::from(index)]);
                        ip += 1;
                    }
                    Op::LoadGlobal(dst, slot) => {
                        let value = &self.globals[slot as usize];
                        if matches!(value, Value::Undef) {
                            general!();
                        }
                        share(&mut reg!(dst), value);
                        ip += 1;
                    }
                    Op::StoreGlobal(src, slot) => {
                        let value = &reg!(src);
                        if !matches!(value, Value::Undef) {
                            share(&mut self.globals[slot as usize], value);
                        }
                        ip += 1;
                    }
                    Op::Add(dst, a, b) => arithmetic!(dst, a, b, checked_add, +),
                    Op::Sub(dst, a, b) => arithmetic!(dst, a, b, checked_sub, -),
                    Op::Mul(dst, a, b) => arithmetic!(dst, a, b, checked_mul, *),
                    Op::AddAssign(dst, src) => arithmetic!(dst, dst, src, checked_add, +),
                    Op::AddInt(dst, a, b) => arithmetic_int!(dst, a, b, checked_add),
                    Op::SubInt(dst, a, b) => arithmetic_int!(dst, a, b, checked_sub),
                    Op::Binary(kind, dst, a, b) => {
                        binary!(kind, dst, calculate(kind, &reg!(a), &reg!(b)));
                    }
                    Op::BinaryInt(kind, dst, a, b) => {
                        let result = match reg!(a) {
                            Value::Int(a) => calculate_int(kind, a, i64::from(b)),
                            Value::Float(a) => calculate_float(kind, a, f64::from(b)),
                            _ => None,
                        };
                        binary!(kind, dst, result);
                    }
                    Op::BinaryConst(kind, dst, a, index) => {
                        let constant = &code.constants[usize::from(index)];
                        binary!(kind, dst, calculate(kind, &reg!(a), constant));
                    }
                    Op::Jump(target) => ip = target as usize,
                    Op::JumpIfFalse(src, target) => jump_if!(src, target, false),
                    Op::JumpIfTrue(src, target) => jump_if!(src, target, true),
                    Op::IfLt(a, b) => compare!(a, b, <),
                    Op::IfLe(a, b) => compare!(a, b, <=),
                    Op::IfEq(a, b) => compare!(a, b, ==),
                    Op::IfNe(a, b) => compare!(a, b, !=),
                    Op::IfLtInt(a, b) => compare_int!(a, b, <),
                    Op::IfLeInt(a, b) => compare_int!(a, b, <=),
                    Op::IfGtInt(a, b) => compare_int!(a, b, >),
                    Op::IfGeInt(a, b) => compare_int!(a, b, >=),
                    Op::IfEqInt(a, b) => compare_int!(a, b, ==),
                    Op::IfNeInt(a, b) => compare_int!(a, b, !=),
                    Op::ForIter(iterator, dst) => advance!(iterator, dst, false),
                    Op::ForNext(iterator, dst) => advance!(iterator, dst, true),
                    Op::Append(dst, src) => {
                        let Value::List(items) = &reg!(dst) else {
                            general!();
                        };
                        items.borrow_mut().push(reg!(src).copied());
                        ip += 1;
                    }
                    Op::Index(dst, target, index) => {
                        if !index_to(regs, dst.into(), target.into(), index.into()) {
                            general!();
                        }
                        ip += 1;
                    }
                    Op::SetIndex(target, index, value) => {
                        if !set_index(&reg!(target), &reg!(index), &reg!(value)) {
                            general!();
                        }
                        ip += 1;
                    }
                    Op::GetAttr(dst, src, name) => {
                        let Value::Instance(instance) = &reg!(src) else {
                            general!();
                        };
                        let cache = &code.caches[usize::from(name)];
                        let Found::Field(slot) = cache.find(instance.class.id, self.class_version)
                        else {
                            general!();
                        };
                        let fields = instance.fields.borrow();
                        match fields.get(slot) {
                            Some(Value::Int(value)) => {
                                let value = *value;
                                drop(fields);
                                put_int(&mut reg!(dst), value);
                            }
                            Some(Value::Float(value)) => {
                                let value = *value;
                                drop(fields);
                                put_float(&mut reg!(dst), value);
                            }
                            None | Some(Value::Undef) => {
                                drop(fields);
                                general!();
                            }
                            Some(value) => {
                                let value = value.copied();
                                drop(fields);
                                reg!(dst) = value;
                            }
                        }
                        ip += 1;
                    }
                    Op::SetAttr(target, name, value) => {
                        let Value::Instance(instance) = &reg!(target) else {
                            general!();
                        };
                        let cache = &code.caches[usize::from(name)];
                        let Found::Field(slot) = cache.find(instance.class.id, self.class_version)
                        else {
                            general!();
                        };
                        let class = &instance.class;
                        if class.guarded.get() && !class.accepts(slot, &reg!(value)) {
                            general!();
                        }
                        let mut fields = instance.fields.borrow_mut();
                        match (fields.get_mut(slot), &reg!(value)) {
                            (Some(Value::Int(field)), Value::Int(value)) => *field = *value,
                            (_, value) => {
                                drop(fields);
                                instance.set_field_at(slot, value.copied());
                            }
                        }
                        ip += 1;
                    }
                    Op::CallMethod(..) | Op::CallMethodOn(..) => {
                        let (start, receiver, name, count) = match *op {
                            Op::CallMethodOn(count, start, receiver, name) => {
                                (start, receiver, name, usize::from(count))
                            }
                            Op::CallMethod(start, name, count) => {
                                (start, start, name, usize::from(count))
                            }
                            _ => leave!(),
                        };
                        let cache = &code.caches[usize::from(name)];
                        let name = code.names[usize::from(name)];
                        let first = usize::from(start);
                        // A cached method of an object, by far the most common case.
                        if let Value::Instance(instance) = &reg!(receiver)
                            && matches!(
                                cache.find(instance.class.id, self.class_version),
                                Found::Function
                            )
                            && let Some(callee) = cache.function()
                            && callee.code.exact == count + 1
                        {
                            if receiver != start {
                                let instance = Rc::clone(instance);
                                place!(&mut regs[first], Value::Instance(instance));
                            }
                            if callee.code.typed {
                                let args = &regs[first..=first + count];
                                attempt!(check_params(&callee.code, args));
                            }
                            enter!(callee, first, first);
                        }
                        let mut found = self.cached(cache, &reg!(receiver));
                        if matches!(found, Found::Nothing | Found::Field(_)) {
                            found = self.find_method(cache, &reg!(receiver), name);
                        }
                        match found {
                            Found::ListAppend if count == 1 => {
                                list_append(regs, receiver.into(), first);
                            }
                            Found::DictGet if count == 1 || count == 2 => {
                                attempt!(dict_get(regs, receiver.into(), first, count == 2));
                            }
                            // Now cached, unless the arguments need binding.
                            Found::Function
                                if cache
                                    .function()
                                    .is_some_and(|callee| callee.code.exact == count + 1) =>
                            {
                                continue;
                            }
                            Found::Native(native) => {
                                if receiver != start {
                                    copy(regs, first, receiver.into());
                                }
                                let args = &regs[first..=first + count];
                                let value = attempt!(self.call_positional(native, args));
                                put(&mut regs[first], value);
                            }
                            _ => leave!(),
                        }
                        ip += 1;
                    }
                    Op::Call(start, count) => {
                        let start = usize::from(start);
                        let args = start + 1..start + 1 + usize::from(count);
                        let native = match &regs[start] {
                            Value::Function(callee) => {
                                if callee.code.exact != args.len() {
                                    leave!();
                                }
                                let callee = Rc::clone(callee);
                                let general = matches!(*callee.code.plan.borrow(), Plan::General);
                                if !general
                                    && let Some(value) = unboxed::call(
                                        &self.globals,
                                        &callee.code,
                                        &regs[args.clone()],
                                        &mut self.integers,
                                    )
                                {
                                    put(&mut regs[start], value);
                                    ip += 1;
                                    continue;
                                }
                                if callee.code.typed {
                                    attempt!(check_params(&callee.code, &regs[args]));
                                }
                                enter!(callee, start + 1, start);
                            }
                            Value::Native(native) => native,
                            Value::Type(kind)
                                if let Some(native) = builtins::constructor(*kind) =>
                            {
                                native
                            }
                            _ => leave!(),
                        };
                        self.in_async = code.linked.chunk.is_async;
                        let value = attempt!(self.call_positional(native, &regs[args]));
                        put(&mut regs[start], value);
                        ip += 1;
                    }
                    Op::Return(_) | Op::ReturnNone => {
                        // `run` finishes the fiber.
                        if current == 0 {
                            leave!();
                        }
                        match *op {
                            Op::Return(src) => fiber.give(Some(src.into())),
                            _ => fiber.give(None),
                        }
                        continue 'frame;
                    }
                    Op::CallKeywords(..)
                    | Op::CallSpread(_)
                    | Op::PushHandler(..)
                    | Op::PopHandler
                    | Op::Context(..)
                    | Op::Await(..) => leave!(),
                    _ => general!(),
                }
            }
        }
    }
}

/// Writes a float into a register.
#[inline]
fn put_float(slot: &mut Value, value: f64) {
    /// Replaces a value of another type.
    #[inline(never)]
    fn replace(slot: &mut Value, value: f64) {
        *slot = Value::Float(value);
    }
    if let Value::Float(old) = slot {
        *old = value;
    } else {
        replace(slot, value);
    }
}

/// Copies a value into a register.
#[inline(never)]
fn share(slot: &mut Value, value: &Value) {
    match value {
        Value::Int(value) => put_int(slot, *value),
        Value::Float(value) => put_float(slot, *value),
        Value::Str(value) => place!(slot, Value::Str(Rc::clone(value))),
        Value::List(value) => place!(slot, Value::List(Rc::clone(value))),
        Value::Dict(value) => place!(slot, Value::Dict(Rc::clone(value))),
        Value::Instance(value) => place!(slot, Value::Instance(Rc::clone(value))),
        Value::Function(value) => place!(slot, Value::Function(Rc::clone(value))),
        Value::Native(value) => place!(slot, Value::Native(value)),
        value => *slot = value.clone(),
    }
}

/// Copies one register into another.
#[inline(never)]
fn copy(regs: &mut [Value], dst: usize, src: usize) {
    if let Ok([slot, value]) = regs.get_disjoint_mut([dst, src]) {
        share(slot, value);
    }
}

/// Runs `regs[dst] = regs[target][index]` for lists and dicts.
#[inline(never)]
fn index_to(regs: &mut [Value], dst: usize, target: usize, index: usize) -> bool {
    let value = match (&regs[target], &regs[index]) {
        (Value::List(items), Value::Int(index)) => {
            let items = items.borrow();
            match usize::try_from(*index).ok().and_then(|it| items.get(it)) {
                Some(value) => value.copied(),
                None => return false,
            }
        }
        (Value::Dict(items), key) => match items.borrow().get(key) {
            Ok(Some(value)) => value.copied(),
            _ => return false,
        },
        _ => return false,
    };
    regs[dst] = value;
    true
}

/// Runs `target[index] = value` for lists and dicts.
#[inline(never)]
fn set_index(target: &Value, index: &Value, value: &Value) -> bool {
    // The old value is dropped after the container is free again.
    let old = match (target, index) {
        (Value::List(items), Value::Int(index)) => {
            let mut items = items.borrow_mut();
            let slot = usize::try_from(*index).ok();
            let Some(slot) = slot.and_then(|index| items.get_mut(index)) else {
                return false;
            };
            Some(std::mem::replace(slot, value.copied()))
        }
        (Value::Dict(items), key) => {
            let Ok(old) = items.borrow_mut().set(key, value.copied()) else {
                return false;
            };
            old
        }
        _ => return false,
    };
    drop(old);
    true
}

/// Runs `list.append` with the argument behind `start`, where the result goes.
#[inline(never)]
fn list_append(regs: &mut [Value], list: usize, start: usize) {
    // The argument is a temporary that nothing reads later, so it moves into the list.
    let item = match &mut regs[start + 1] {
        Value::Int(value) => Value::Int(*value),
        item => std::mem::take(item),
    };
    if let Value::List(items) = &regs[list] {
        items.borrow_mut().push(item);
    }
    regs[start] = Value::None;
}

/// Runs `dict.get` with the arguments behind `start`, where the result goes.
#[inline(never)]
fn dict_get(regs: &mut [Value], dict: usize, start: usize, has_default: bool) -> Result<()> {
    let value = match &regs[dict] {
        Value::Dict(items) => items.borrow().get(&regs[start + 1])?.map(Value::copied),
        _ => None,
    };
    regs[start] = match value {
        Some(value) => value,
        None if has_default => std::mem::take(&mut regs[start + 2]),
        None => Value::None,
    };
    Ok(())
}

/// Applies an operator when both operands are numbers and the result is simple.
#[inline]
fn calculate(op: BinaryOp, left: &Value, right: &Value) -> Option<Number> {
    match (left, right) {
        (Value::Int(a), Value::Int(b)) => calculate_int(op, *a, *b),
        (Value::Float(a), Value::Float(b)) => calculate_float(op, *a, *b),
        (Value::Float(a), Value::Int(b)) => calculate_float(op, *a, *b as f64),
        (Value::Int(a), Value::Float(b)) => calculate_float(op, *a as f64, *b),
        _ => None,
    }
}

#[inline]
fn calculate_float(op: BinaryOp, a: f64, b: f64) -> Option<Number> {
    Some(Number::Float(match op {
        BinaryOp::Add => a + b,
        BinaryOp::Sub => a - b,
        BinaryOp::Mul => a * b,
        BinaryOp::Div if b != 0.0 => a / b,
        _ => return None,
    }))
}

#[inline]
fn calculate_int(op: BinaryOp, a: i64, b: i64) -> Option<Number> {
    Some(Number::Int(match op {
        BinaryOp::Mul => a.checked_mul(b)?,
        // For a positive divisor, Euclidean division rounds like Python.
        BinaryOp::Mod if b > 0 => a.rem_euclid(b),
        BinaryOp::FloorDiv if b > 0 => a.div_euclid(b),
        BinaryOp::BitAnd => a & b,
        BinaryOp::BitOr => a | b,
        BinaryOp::BitXor => a ^ b,
        BinaryOp::Shr if (0..64).contains(&b) => a >> b,
        BinaryOp::Div if b != 0 && a.unsigned_abs() <= EXACT && b.unsigned_abs() <= EXACT => {
            return Some(Number::Float(a as f64 / b as f64));
        }
        _ => return None,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::number::arithmetic;

    /// Whatever the fast lane answers has to match the general implementation.
    #[test]
    fn numbers_match_the_general_path() {
        let edges = [
            0,
            1,
            -1,
            2,
            -2,
            3,
            7,
            -7,
            63,
            64,
            1 << 53,
            i64::MAX,
            i64::MIN,
        ];
        let mut values: Vec<Value> = edges.into_iter().map(Value::Int).collect();
        values.extend([0.0, -0.0, 0.5, -2.5, 1e300, f64::INFINITY].map(Value::Float));
        let operators = [
            BinaryOp::Add,
            BinaryOp::Sub,
            BinaryOp::Mul,
            BinaryOp::Div,
            BinaryOp::FloorDiv,
            BinaryOp::Mod,
            BinaryOp::Pow,
            BinaryOp::BitAnd,
            BinaryOp::BitOr,
            BinaryOp::BitXor,
            BinaryOp::Shl,
            BinaryOp::Shr,
        ];
        let mut checked = 0;
        for op in operators {
            for left in &values {
                for right in &values {
                    let Some(quick) = calculate(op, left, right) else {
                        continue;
                    };
                    let quick = match quick {
                        Number::Int(value) => Value::Int(value),
                        Number::Float(value) => Value::Float(value),
                    };
                    let (Some(a), Some(b)) = (left.number(), right.number()) else {
                        continue;
                    };
                    let general = arithmetic(op, &a, &b).ok().flatten();
                    // The text keeps `-0.0` apart from `0.0` and makes NaN equal to itself.
                    assert_eq!(
                        format!("{:?}", Some(&quick)),
                        format!("{:?}", general.as_ref()),
                        "{left:?} {op:?} {right:?}"
                    );
                    checked += 1;
                }
            }
        }
        assert!(checked > 500, "{checked}");
    }
}
