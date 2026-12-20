//! Instructions that neither jump nor call a function of the program.
//!
//! `quick` runs the common cases of frequent instructions. Everything that it leaves behind,
//! such as operators of classes and errors, is here.

use std::cell::RefCell;
use std::rc::Rc;

use rsl_bytecode::{BinaryOp, Capture, Constant, NO_NAME, Op};

use crate::error::{Raise, Result, raise, type_error, value_error};
use crate::interp::{
    Vm, make_dict, make_set, matches_type, place, put, take_range, undefined, unset_cell,
    wrong_type,
};
use crate::ops::class_method;
use crate::value::{Field, Found, Function, Str, Super, Value};

/// Name of the type of a value as Python spells it in messages.
fn python_name(value: &Value) -> String {
    match value {
        Value::None => "NoneType".to_string(),
        value => value.type_name(),
    }
}

impl Vm {
    /// Splits the items of an iterable for a target with `*rest`: items before it, a list of
    /// the middle, and items after it.
    fn unpack_star(&mut self, value: &Value, before: usize, after: usize) -> Result<Vec<Value>> {
        let mut items = self.collect(value)?;
        let needed = before + after;
        if items.len() < needed {
            return Err(value_error(format!(
                "not enough values to unpack (expected at least {needed}, got {})",
                items.len()
            )));
        }
        let tail = items.split_off(items.len() - after);
        let middle = items.split_off(before);
        items.push(Value::list(middle));
        items.extend(tail);
        Ok(items)
    }

    /// Adds the items of an iterable to the list or set `target`, for `*items` in a display.
    fn splat(&mut self, target: &Value, source: &Value) -> Result<()> {
        let iterable = match source {
            Value::Instance(_) => {
                class_method(source, "__iter__").is_some()
                    || class_method(source, "__next__").is_some()
            }
            Value::Range(_)
            | Value::List(_)
            | Value::Tuple(_)
            | Value::Str(_)
            | Value::Bytes(_)
            | Value::Dict(_)
            | Value::Set(_)
            | Value::Iter(_) => true,
            Value::Host(object) => object.file().is_some(),
            _ => false,
        };
        if !iterable {
            let name = python_name(source);
            // Lists and tuples name the star, sets only the failed iteration.
            return Err(type_error(if matches!(target, Value::Set(_)) {
                format!("'{name}' object is not iterable")
            } else {
                format!("Value after * must be an iterable, not {name}")
            }));
        }
        let items = self.collect(source)?;
        match target {
            Value::List(list) => list.borrow_mut().extend(items),
            Value::Set(set) => {
                for item in items {
                    set.borrow_mut().insert(item, Value::None)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Runs one instruction of `function`. `ip` points behind it.
    #[inline(never)]
    pub fn step(
        &mut self,
        op: Op,
        function: &Function,
        regs: &mut [Value],
        ip: usize,
    ) -> Result<()> {
        let code = &*function.code;
        /// Register operand.
        macro_rules! reg {
            ($index:expr) => {
                regs[$index as usize]
            };
        }
        macro_rules! binary {
            ($kind:expr, $dst:expr, $a:expr, $b:expr) => {{
                let value = self.binary($kind, &reg!($a), $b)?;
                put(&mut reg!($dst), value);
            }};
        }
        match op {
            Op::LoadGlobal(dst, slot) => {
                let value = self.globals[slot as usize].clone();
                if matches!(value, Value::Undef) {
                    return Err(undefined(self.global_names[slot as usize].as_str()));
                }
                put(&mut reg!(dst), value);
            }
            Op::CheckLocal(src, name) => {
                if matches!(reg!(src), Value::Undef) {
                    return Err(undefined(code.names[usize::from(name)].as_str()));
                }
            }
            Op::NewCell(dst) => {
                let value = std::mem::take(&mut reg!(dst));
                put(&mut reg!(dst), Value::Cell(Rc::new(RefCell::new(value))));
            }
            Op::LoadCell(dst, src) => {
                let value = match &reg!(src) {
                    Value::Cell(cell) => cell.borrow().clone(),
                    _ => Value::Undef,
                };
                if matches!(value, Value::Undef) {
                    return Err(unset_cell(code, ip));
                }
                put(&mut reg!(dst), value);
            }
            Op::StoreCell(dst, src) => {
                let value = reg!(src).clone();
                if let Value::Cell(cell) = &reg!(dst) {
                    let old = cell.replace(value);
                    drop(old);
                }
            }
            Op::LoadFree(dst, index) => {
                let value = function.cells[usize::from(index)].borrow().clone();
                if matches!(value, Value::Undef) {
                    return Err(unset_cell(code, ip));
                }
                put(&mut reg!(dst), value);
            }
            Op::StoreFree(index, src) => {
                let old = function.cells[usize::from(index)].replace(reg!(src).clone());
                drop(old);
            }
            Op::Add(dst, a, b) => binary!(BinaryOp::Add, dst, a, &reg!(b)),
            Op::Sub(dst, a, b) => binary!(BinaryOp::Sub, dst, a, &reg!(b)),
            Op::Mul(dst, a, b) => binary!(BinaryOp::Mul, dst, a, &reg!(b)),
            Op::AddInt(dst, a, b) => binary!(BinaryOp::Add, dst, a, &Value::Int(b.into())),
            Op::SubInt(dst, a, b) => binary!(BinaryOp::Sub, dst, a, &Value::Int(b.into())),
            Op::Binary(op, dst, a, b) => binary!(op, dst, a, &reg!(b)),
            Op::BinaryInt(op, dst, a, b) => binary!(op, dst, a, &Value::Int(b.into())),
            Op::BinaryConst(op, dst, a, index) => {
                binary!(op, dst, a, &code.constants[usize::from(index)]);
            }
            Op::AddAssign(dst, src) => {
                let value = reg!(src).clone();
                let mut target = std::mem::take(&mut reg!(dst));
                let result = self.add_assign(&mut target, &value);
                put(&mut reg!(dst), target);
                result?;
            }
            Op::Index(dst, target, index) => {
                let value = self.index(&reg!(target), &reg!(index))?;
                put(&mut reg!(dst), value);
            }
            Op::Unary(op, dst, a) => {
                let value = self.unary(op, &reg!(a))?;
                put(&mut reg!(dst), value);
            }
            Op::MakeList(dst, start, count) => {
                let items = take_range(regs, start, usize::from(count));
                put(&mut reg!(dst), Value::list(items));
            }
            Op::MakeTuple(dst, start, count) => {
                let items = take_range(regs, start, usize::from(count));
                put(&mut reg!(dst), Value::tuple(items));
            }
            Op::MakeSet(dst, start, count) => {
                let items = take_range(regs, start, usize::from(count));
                put(&mut reg!(dst), make_set(items)?);
            }
            Op::MakeDict(dst, start, count) => {
                let items = take_range(regs, start, usize::from(count) * 2);
                put(&mut reg!(dst), make_dict(items)?);
            }
            Op::Append(dst, src) => {
                let value = reg!(src).clone();
                match &reg!(dst) {
                    Value::List(items) => items.borrow_mut().push(value),
                    Value::Set(items) => {
                        let added = items.borrow_mut().insert(value, Value::None);
                        added?;
                    }
                    _ => {}
                }
            }
            Op::DictSet(dst, key, value) => {
                if let Value::Dict(items) = &reg!(dst) {
                    let added = items
                        .borrow_mut()
                        .insert(reg!(key).clone(), reg!(value).clone());
                    added?;
                }
            }
            Op::Extend(dst, src) => {
                self.extend_arguments(&reg!(dst), &reg!(src))?;
            }
            Op::SetIndex(target, index, value) => {
                self.set_index(&reg!(target), &reg!(index), &reg!(value))?;
            }
            Op::DelIndex(target, index) => {
                self.del_index(&reg!(target), &reg!(index))?;
            }
            Op::MakeSlice(dst, start) => {
                let mut items = take_range(regs, start, 3).into_iter();
                let mut next = || items.next().unwrap_or(Value::None);
                put(
                    &mut reg!(dst),
                    Value::Slice(Rc::new([next(), next(), next()])),
                );
            }
            Op::GetAttr(dst, src, name) => {
                let cache = &code.caches[usize::from(name)];
                let name = code.names[usize::from(name)];
                if let Value::Instance(instance) = &reg!(src)
                    && let Some(slot) = instance.class.layout.borrow().slot(name)
                {
                    cache.remember(instance.class.id, self.class_version, Found::Field(slot));
                }
                let value = self.get_attr(&reg!(src), name)?;
                put(&mut reg!(dst), value);
            }
            Op::SetAttr(target, name, value) => {
                let cache = &code.caches[usize::from(name)];
                let name = code.names[usize::from(name)];
                let target = &reg!(target);
                let slot = self.set_attr(target, name, reg!(value).clone())?;
                if let (Value::Instance(instance), Some(slot)) = (target, slot) {
                    cache.remember(instance.class.id, self.class_version, Found::Field(slot));
                }
            }
            Op::DelAttr(target, name) => {
                let name = code.names[usize::from(name)];
                Self::del_attr(&reg!(target), name)?;
            }
            Op::GetIter(dst, src) => {
                let value = self.get_iter(&reg!(src))?;
                put(&mut reg!(dst), value);
            }
            Op::Unpack(src, start, count) => {
                let value = reg!(src).clone();
                let items = self.unpack(&value, usize::from(count))?;
                for (offset, item) in (usize::from(start)..).zip(items) {
                    regs[offset] = item;
                }
            }
            Op::UnpackStar(src, start, before, after) => {
                let value = reg!(src).clone();
                let items = self.unpack_star(&value, usize::from(before), usize::from(after))?;
                for (offset, item) in (usize::from(start)..).zip(items) {
                    regs[offset] = item;
                }
            }
            Op::Splat(dst, src) => {
                let value = reg!(src).clone();
                self.splat(&reg!(dst), &value)?;
            }
            Op::ToTuple(dst, src) => {
                let items = match &reg!(src) {
                    Value::List(items) => items.borrow().clone(),
                    _ => Vec::new(),
                };
                put(&mut reg!(dst), Value::tuple(items));
            }
            Op::MergeDict(dst, src) => {
                let Value::Dict(source) = &reg!(src) else {
                    return Err(type_error(format!(
                        "'{}' object is not a mapping",
                        python_name(&reg!(src))
                    )));
                };
                let entries: Vec<_> = source
                    .borrow()
                    .iter()
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect();
                if let Value::Dict(target) = &reg!(dst) {
                    for (key, value) in entries {
                        target.borrow_mut().insert(key, value)?;
                    }
                }
            }
            Op::MakeFunction(dst, index, start) => {
                let nested = code.function(usize::from(index));
                let chunk = &nested.linked.chunk;
                let count = chunk
                    .params
                    .iter()
                    .filter(|param| param.default.is_some())
                    .count();
                let cells = chunk
                    .captures
                    .iter()
                    .map(|capture| match *capture {
                        Capture::Local(index) => match &reg!(index) {
                            Value::Cell(cell) => Rc::clone(cell),
                            _ => Rc::default(),
                        },
                        Capture::Free(index) => Rc::clone(&function.cells[usize::from(index)]),
                    })
                    .collect();
                let defaults = take_range(regs, start, count);
                reg!(dst) = Value::Function(Rc::new(Function {
                    code: nested,
                    defaults: RefCell::new(defaults),
                    cells,
                    owner: RefCell::new(None),
                }));
            }
            Op::MakeClass(dst, name, start) => {
                let count = match code.ops[ip] {
                    Op::Arity(count) => usize::from(count),
                    _ => 0,
                };
                let bases = take_range(regs, start, count);
                let name = code.names[usize::from(name)].as_str();
                let class = self.make_class(name, &bases)?;
                class.namespace.set(code.linked.namespace);
                put(&mut reg!(dst), Value::Class(class));
            }
            Op::SetMember(target, name, value) => {
                if let Value::Class(class) = &reg!(target) {
                    let name = code.names[usize::from(name)];
                    self.set_member(class, name, reg!(value).clone());
                }
            }
            Op::DeclareField(in_body, target, name, ty) => {
                if let Value::Class(class) = &reg!(target) {
                    class.declare(Field {
                        name: code.names[usize::from(name)],
                        ty: code.linked.chunk.types[usize::from(ty)].clone(),
                        in_body,
                    });
                }
            }
            Op::Super(dst, src) => {
                let owner = function
                    .owner
                    .borrow()
                    .as_ref()
                    .and_then(std::rc::Weak::upgrade);
                let Some(owner) = owner else {
                    return Err(raise(
                        "RuntimeError",
                        "super() must be used directly inside a method",
                    ));
                };
                let receiver = reg!(src).clone();
                reg!(dst) = Value::Super(Rc::new(Super { receiver, owner }));
            }
            Op::Raise(src) => {
                let value = reg!(src).clone();
                return Err(self.raise_value(value));
            }
            Op::Reraise(src) => {
                let value = reg!(src).clone();
                let mut error = Raise::object(value.clone());
                if let Value::Instance(instance) = &value
                    && let Some(origin) = instance.origin.borrow().as_deref().cloned()
                {
                    error.origin = Some(origin.location);
                    error.trace = origin.trace;
                    error.again = true;
                }
                return Err(error);
            }
            Op::RaiseNothing => {
                return Err(raise("RuntimeError", "no active exception to raise again"));
            }
            Op::RaiseAssert(src) => {
                let text = self.str(&reg!(src))?;
                return Err(raise("AssertionError", text));
            }
            Op::AssertValues(equality, start, count) => {
                let start = usize::from(start);
                let values = &regs[start..=start + 2 * usize::from(count)];
                return Err(self.assert_values(equality, values)?);
            }
            Op::MatchException(dst, exception, expected) => {
                let matched = Self::exception_matches(&reg!(exception), &reg!(expected))?;
                put(&mut reg!(dst), Value::Bool(matched));
            }
            Op::Cast(src, index) => {
                let ty = &code.linked.chunk.types[usize::from(index)];
                if !matches_type(&reg!(src), ty) {
                    return Err(wrong_type(ty, &reg!(src)));
                }
            }
            Op::Import(dst, name) => {
                let name = code.names[usize::from(name)].as_str();
                let module = self.import(name)?;
                put(&mut reg!(dst), module);
            }
            Op::ImportFrom(dst, module, name) => {
                let module = code.names[usize::from(module)].as_str();
                let name = code.names[usize::from(name)];
                let value = self.import_from(code.linked.namespace, module, name)?;
                put(&mut reg!(dst), value);
            }
            Op::Format(repr, dst, src, spec) => {
                let value = &reg!(src);
                let text = match value {
                    Value::Str(_) if !repr && spec == NO_NAME => value.clone(),
                    value => {
                        let spec = match code.linked.chunk.constants.get(usize::from(spec)) {
                            Some(Constant::String(spec)) => spec.as_str(),
                            _ => "",
                        };
                        Value::str(self.format(value, repr, spec)?)
                    }
                };
                put(&mut reg!(dst), text);
            }
            Op::Concat(dst, start, count) => {
                let start = usize::from(start);
                let mut block = Rc::new(Str::default());
                // Written in place: a finished string would have to be copied into its block.
                if let Some(text) = Rc::get_mut(&mut block) {
                    for part in &regs[start..start + usize::from(count)] {
                        match part {
                            Value::Str(part) => text.push_str(part),
                            Value::Int(number) => {
                                text.push_str(itoa::Buffer::new().format(*number));
                            }
                            part => text.push_str(&self.format(part, false, "")?),
                        }
                    }
                }
                place!(&mut reg!(dst), Value::Str(block));
            }
            Op::Echo(src) => {
                if !matches!(reg!(src), Value::None) {
                    let text = self.repr(&reg!(src))?;
                    self.output.write(&text);
                    self.output.write("\n");
                }
            }
            Op::CheckAwaited(src) => {
                if let Value::Host(object) = &reg!(src)
                    && object.is_pending()
                {
                    return Err(type_error(
                        "this call needs `await`, without it nothing happens",
                    ));
                }
            }
            Op::Arity(_)
            | Op::Move(..)
            | Op::LoadConst(..)
            | Op::LoadInt(..)
            | Op::StoreGlobal(..)
            | Op::Jump(_)
            | Op::JumpIfFalse(..)
            | Op::JumpIfTrue(..)
            | Op::IfLt(..)
            | Op::IfLe(..)
            | Op::IfEq(..)
            | Op::IfNe(..)
            | Op::IfLtInt(..)
            | Op::IfLeInt(..)
            | Op::IfGtInt(..)
            | Op::IfGeInt(..)
            | Op::IfEqInt(..)
            | Op::IfNeInt(..)
            | Op::ForIter(..)
            | Op::ForNext(..)
            | Op::Call(..)
            | Op::CallMethod(..)
            | Op::CallMethodOn(..)
            | Op::CallKeywords(..)
            | Op::CallSpread(_)
            | Op::Return(_)
            | Op::ReturnNone
            | Op::PushHandler(..)
            | Op::PopHandler
            | Op::Context(..)
            | Op::Await(..) => {
                debug_assert!(matches!(op, Op::Arity(_)), "{op:?} belongs to the loop");
            }
        }
        Ok(())
    }
}
