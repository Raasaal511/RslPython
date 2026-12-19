//! The interpreter: linking, the instruction loop, calls, and exception handling.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use rsl_bytecode::{BinaryOp, Capture, Chunk, Constant, NO_NAME, Op, ParamKind, Type};
use rsl_diagnostics::ErrorCode;

use crate::builtins;
use crate::dict::Dict;
use crate::error::{Location, Raise, Raised, Result, raise, raise_code, type_error};
use crate::format::format_value;
use crate::http::{self, Pending};
use crate::methods::find_method;
use crate::modules::Output;
use crate::unboxed::{self, Plan};
use crate::value::{
    AttrCache, BuiltinType, Class, Code, Found, Function, Instance, Iter, Layout, Linked, Method,
    ModuleObject, Native, Range, Super, Sym, SymMap, Value,
};

/// Calls that may be active in one fiber.
const MAX_FRAMES: usize = 10_000;
/// Native functions that may call back into the interpreter inside each other.
const MAX_DEPTH: usize = 150;
/// Class numbers below this belong to builtin types.
const FIRST_CLASS: u32 = 100;

/// Active call.
struct Frame {
    function: Rc<Function>,
    /// Next instruction.
    ip: usize,
    /// First register.
    base: usize,
    /// Register of the caller that receives the result.
    target: usize,
    /// Result of a constructor call, which replaces the value returned by `__init__`.
    instance: Option<Value>,
}

/// Protected region.
struct Handler {
    frame: usize,
    target: usize,
    register: usize,
}

/// Independent call stack. A server runs one for each request.
#[derive(Default)]
pub struct Fiber {
    registers: Vec<Value>,
    frames: Vec<Frame>,
    handlers: Vec<Handler>,
    /// `await` gives control back instead of blocking.
    pub can_park: bool,
    /// Register that waits for an awaited result.
    awaiting: usize,
}

/// Why a fiber stopped.
pub enum Step {
    /// The first call returned.
    Done(Value),
    /// The fiber waits for this work. Continue it with `Vm::resume`.
    Parked(Pending),
}

/// Call that is ready to run.
enum Prepared {
    /// The callee already finished.
    Value(Value),
    /// User function with bound parameters.
    Frame(Rc<Function>, Vec<Value>, Option<Value>),
}

/// How a method call passes its receiver.
enum Target {
    /// The receiver is the first argument.
    Bound(Value),
    /// The callee does not take the receiver.
    Plain(Value),
}

/// Global names of one module.
#[derive(Clone, Debug, Default)]
pub struct Namespace {
    /// Slot of each name.
    pub slots: SymMap<u32>,
}

/// Interpreter state shared by every fiber of one thread.
pub struct Vm {
    /// Values of all global names.
    pub globals: Vec<Value>,
    /// Global names by slot, used in errors.
    pub global_names: Vec<Sym>,
    /// Modules written in the language.
    pub namespaces: Vec<Namespace>,
    /// Imported modules.
    pub modules: HashMap<String, Value>,
    /// Directories searched by `import`.
    pub search_paths: Vec<PathBuf>,
    /// Builtin names.
    pub builtins: SymMap<Value>,
    /// Builtin exception classes.
    pub exceptions: HashMap<&'static str, Rc<Class>>,
    /// Destination of `print`.
    pub output: Output,
    /// Containers being converted to text, used to stop at cycles.
    pub printing: Vec<usize>,
    /// Containers being compared inside each other.
    pub comparing: usize,
    /// Code prepared for shared bytecode, by address.
    codes: HashMap<usize, Rc<Code>>,
    next_class: u32,
    /// Changes whenever a class member may hide or replace a cached one.
    class_version: u32,
    depth: usize,
    spare: Vec<Fiber>,
    /// Registers of functions that run on plain integers.
    integers: Vec<i64>,
    /// Interned `__init__`.
    init: Sym,
    /// The current call comes from `async def`, so network calls return pending work.
    pub in_async: bool,
}

impl Vm {
    /// Creates an interpreter with builtins.
    pub fn new(output: Output) -> Self {
        let mut vm = Self {
            globals: Vec::new(),
            global_names: Vec::new(),
            namespaces: Vec::new(),
            modules: HashMap::new(),
            search_paths: Vec::new(),
            builtins: SymMap::default(),
            exceptions: HashMap::new(),
            output,
            printing: Vec::new(),
            comparing: 0,
            codes: HashMap::new(),
            next_class: FIRST_CLASS,
            class_version: 1,
            depth: 0,
            spare: Vec::new(),
            integers: Vec::new(),
            init: Sym::new("__init__"),
            in_async: false,
        };
        for (name, parent) in rsl_types::EXCEPTIONS {
            let bases = vm.exceptions.get(parent).cloned().into_iter().collect();
            let class = vm.new_class(name, bases, *name == "BaseException");
            vm.exceptions.insert(name, Rc::clone(&class));
            vm.builtins.insert(Sym::new(name), Value::Class(class));
        }
        builtins::install(&mut vm.builtins);
        vm
    }

    // Linking ----------------------------------------------------------------------------------

    /// Adds a namespace for a module.
    pub fn add_namespace(&mut self) -> usize {
        self.namespaces.push(Namespace::default());
        self.namespaces.len() - 1
    }

    fn slot(&mut self, namespace: usize, name: Sym) -> u32 {
        if let Some(slot) = self.namespaces[namespace].slots.get(&name) {
            return *slot;
        }
        let slot = u32::try_from(self.globals.len()).unwrap_or(u32::MAX);
        // A module name starts as the builtin, and an assignment replaces it.
        self.globals
            .push(self.builtins.get(&name).cloned().unwrap_or_default());
        self.global_names.push(name);
        self.namespaces[namespace].slots.insert(name, slot);
        slot
    }

    /// Resolves the global names of compiled code.
    pub fn link(&mut self, chunk: &Arc<Chunk>, namespace: usize) -> Arc<Linked> {
        let ops = chunk
            .code
            .iter()
            .map(|op| match *op {
                Op::LoadGlobal(reg, name) => Op::LoadGlobal(
                    reg,
                    self.slot(namespace, Sym::new(&chunk.names[name as usize])),
                ),
                Op::StoreGlobal(reg, name) => Op::StoreGlobal(
                    reg,
                    self.slot(namespace, Sym::new(&chunk.names[name as usize])),
                ),
                op => op,
            })
            .collect();
        let functions = chunk
            .functions
            .iter()
            .map(|function| self.link(function, namespace))
            .collect();
        Arc::new(Linked {
            chunk: Arc::clone(chunk),
            ops,
            functions,
        })
    }

    /// Prepares shared code once for this interpreter.
    pub fn code(&mut self, linked: &Arc<Linked>) -> Rc<Code> {
        Rc::clone(
            self.codes
                .entry(Arc::as_ptr(linked).addr())
                .or_insert_with(|| Rc::new(Code::new(Arc::clone(linked)))),
        )
    }

    /// Runs a module body.
    pub fn run_module(&mut self, chunk: &Arc<Chunk>, namespace: usize) -> Result<()> {
        let linked = self.link(chunk, namespace);
        let function = Rc::new(Function {
            code: Rc::new(Code::new(linked)),
            defaults: RefCell::new(Vec::new()),
            cells: Vec::new(),
            owner: RefCell::new(None),
        });
        self.call_prepared(Prepared::Frame(function, Vec::new(), None))?;
        Ok(())
    }

    // Classes ----------------------------------------------------------------------------------

    fn new_class(&mut self, name: &str, bases: Vec<Rc<Class>>, root_exception: bool) -> Rc<Class> {
        let id = self.next_class;
        self.next_class += 1;
        Rc::new(Class {
            name: name.to_string(),
            id,
            ancestors: linearize(&bases),
            is_exception: root_exception || bases.iter().any(|base| base.is_exception),
            bases,
            members: RefCell::new(SymMap::default()),
            layout: RefCell::new(Layout::default()),
        })
    }

    /// Creates a class from base values.
    pub fn make_class(&mut self, name: &str, bases: &[Value]) -> Result<Rc<Class>> {
        let mut classes = Vec::new();
        for base in bases {
            match base {
                Value::Class(class) => classes.push(Rc::clone(class)),
                Value::Type(BuiltinType::Object) => {}
                other => {
                    return Err(type_error(format!(
                        "cannot inherit from `{}`",
                        self.repr(other)?
                    )));
                }
            }
        }
        Ok(self.new_class(name, classes, false))
    }

    /// Adds or replaces a class member.
    pub fn set_member(&mut self, class: &Rc<Class>, name: Sym, value: Value) {
        if let Value::Function(function) = &value {
            let mut owner = function.owner.borrow_mut();
            if owner.is_none() {
                *owner = Some(Rc::downgrade(class));
            }
        }
        if let Value::Descriptor(descriptor) = &value
            && let Value::Function(function) = &descriptor.function
        {
            let mut owner = function.owner.borrow_mut();
            if owner.is_none() {
                *owner = Some(Rc::downgrade(class));
            }
        }
        class.members.borrow_mut().insert(name, value);
        self.class_version += 1;
    }

    /// Writes an instance field that the attribute cache did not know.
    pub fn add_field(&mut self, instance: &Instance, name: Sym, value: Value) -> usize {
        let known = instance.class.layout.borrow().slot(name);
        let slot = known.unwrap_or_else(|| {
            if instance.class.lookup_sym(name).is_some() {
                // The new field hides a class member that caches may hold.
                self.class_version += 1;
            }
            instance.class.layout.borrow_mut().add(name)
        });
        instance.set_field_at(slot, value);
        slot
    }

    // Exceptions -------------------------------------------------------------------------------

    /// Creates an exception object of a builtin class.
    pub fn new_exception(&self, kind: &str, args: Vec<Value>) -> Value {
        let class = self
            .exceptions
            .get(kind)
            .or_else(|| self.exceptions.get("Exception"));
        let Some(class) = class else {
            return Value::None;
        };
        let instance = Instance::new(Rc::clone(class));
        instance.set_field(Sym::new("args"), Value::tuple(args));
        Value::Instance(Rc::new(instance))
    }

    /// Converts a raise into the exception object that a program sees.
    pub fn exception_object(&self, raised: Raise) -> Value {
        let value = match raised.raised {
            Raised::Object(value) => value,
            Raised::Runtime { kind, message } => {
                self.new_exception(kind, vec![Value::str(message)])
            }
        };
        if let Value::Instance(instance) = &value
            && let Some(origin) = raised.origin
        {
            *instance.origin.borrow_mut() = Some(Box::new(origin));
        }
        value
    }

    /// Text of an uncaught exception, such as `ValueError: bad input`.
    pub fn describe_raise(&mut self, raised: &Raise) -> String {
        match &raised.raised {
            Raised::Runtime { kind, message } => format!("{kind}: {message}"),
            Raised::Object(value) => {
                let kind = value.type_name();
                let message = self.str(value).unwrap_or_default();
                if message.is_empty() {
                    kind
                } else {
                    format!("{kind}: {message}")
                }
            }
        }
    }

    fn raise_value(&mut self, value: Value) -> Box<Raise> {
        let value = match value {
            Value::Class(class) if class.is_exception => {
                match self.call(&Value::Class(class), Vec::new()) {
                    Ok(value) => value,
                    Err(raised) => return raised,
                }
            }
            value => value,
        };
        match &value {
            Value::Instance(instance) if instance.class.is_exception => Raise::object(value),
            other => type_error(format!(
                "exceptions must derive from `BaseException`, found `{}`",
                other.type_name()
            )),
        }
    }

    fn exception_matches(exception: &Value, expected: &Value) -> Result<bool> {
        match expected {
            Value::Class(class) if class.is_exception => Ok(matches!(
                exception,
                Value::Instance(instance) if instance.class.inherits(class)
            )),
            Value::Tuple(items) => {
                for item in items.iter() {
                    if Self::exception_matches(exception, item)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            other => Err(type_error(format!(
                "`except` expects an exception class, found `{}`",
                other.type_name()
            ))),
        }
    }

    // Calls ------------------------------------------------------------------------------------

    /// Calls a value with positional arguments and waits for the result.
    pub fn call(&mut self, callee: &Value, args: Vec<Value>) -> Result {
        let prepared = self.prepare(callee, args, Vec::new())?;
        self.call_prepared(prepared)
    }

    /// Calls a method by name.
    pub fn call_method(&mut self, receiver: &Value, name: &str, mut args: Vec<Value>) -> Result {
        match self.method(receiver, Sym::new(name), None)? {
            Target::Bound(callee) => {
                args.insert(0, receiver.clone());
                self.call(&callee, args)
            }
            Target::Plain(callee) => self.call(&callee, args),
        }
    }

    fn call_prepared(&mut self, prepared: Prepared) -> Result {
        let mut fiber = match self.start(prepared)? {
            Ok(fiber) => fiber,
            Err(value) => return Ok(value),
        };
        if self.depth >= MAX_DEPTH {
            return Err(raise(
                "RecursionError",
                "too many nested calls from native code",
            ));
        }
        self.depth += 1;
        let mut step = self.run(&mut fiber, None);
        while let Ok(Step::Parked(pending)) = step {
            step = match http::finish(pending) {
                Ok(finished) => {
                    let value = finished.into_value();
                    self.resume(&mut fiber, Ok(value))
                }
                Err(raised) => self.resume(&mut fiber, Err(raised)),
            };
        }
        self.depth -= 1;
        self.recycle(fiber);
        match step? {
            Step::Done(value) => Ok(value),
            Step::Parked(_) => Ok(Value::None),
        }
    }

    /// Returns a finished fiber to the pool.
    pub fn recycle(&mut self, mut fiber: Fiber) {
        if self.spare.len() < 64 && fiber.registers.len() <= 4096 {
            fiber.reset();
            self.spare.push(fiber);
        }
    }

    /// Prepares a call as a new fiber, or returns its value when it needs none.
    pub fn start_call(
        &mut self,
        callee: &Value,
        args: Vec<Value>,
    ) -> Result<std::result::Result<Fiber, Value>> {
        let prepared = self.prepare(callee, args, Vec::new())?;
        self.start(prepared)
    }

    fn start(&mut self, prepared: Prepared) -> Result<std::result::Result<Fiber, Value>> {
        let (function, locals, instance) = match prepared {
            Prepared::Value(value) => return Ok(Err(value)),
            Prepared::Frame(function, locals, instance) => (function, locals, instance),
        };
        let mut fiber = self.spare.pop().unwrap_or_default();
        fiber.push(function, 0, 0, instance)?;
        for (slot, value) in fiber.registers.iter_mut().zip(locals) {
            *slot = value;
        }
        Ok(Ok(fiber))
    }

    /// Binds arguments and finds the function that a call runs.
    fn prepare(
        &mut self,
        callee: &Value,
        mut args: Vec<Value>,
        keywords: Vec<(String, Value)>,
    ) -> Result<Prepared> {
        match callee {
            Value::Function(function) => {
                let locals = Self::bind(function, args, keywords)?;
                Ok(Prepared::Frame(Rc::clone(function), locals, None))
            }
            Value::Native(native) => self
                .call_native(native, &args, keywords)
                .map(Prepared::Value),
            Value::Method(method) => {
                args.insert(0, method.receiver.clone());
                self.prepare(&method.function, args, keywords)
            }
            Value::Type(kind) => {
                let Some(native) = builtins::constructor(*kind) else {
                    return Err(type_error(format!("cannot create `{}`", kind.name())));
                };
                self.call_native(native, &args, keywords)
                    .map(Prepared::Value)
            }
            Value::Class(class) => {
                let instance = Rc::new(Instance::new(Rc::clone(class)));
                if class.is_exception {
                    instance.set_field(Sym::new("args"), Value::tuple(args.clone()));
                }
                let value = Value::Instance(instance);
                match class.lookup("__init__") {
                    Some(Value::Function(init)) => {
                        args.insert(0, value.clone());
                        let locals = Self::bind(&init, args, keywords)?;
                        Ok(Prepared::Frame(init, locals, Some(value)))
                    }
                    _ if class.is_exception && keywords.is_empty() => Ok(Prepared::Value(value)),
                    _ if args.is_empty() && keywords.is_empty() => Ok(Prepared::Value(value)),
                    _ => Err(arity(format!("{}() takes no arguments", class.name))),
                }
            }
            Value::Instance(instance) => match instance.class.lookup("__call__") {
                Some(function) => {
                    args.insert(0, callee.clone());
                    self.prepare(&function, args, keywords)
                }
                None => Err(not_callable(callee)),
            },
            Value::Descriptor(descriptor)
                if descriptor.kind == crate::value::DescriptorKind::Static =>
            {
                self.prepare(&descriptor.function, args, keywords)
            }
            _ => Err(not_callable(callee)),
        }
    }

    /// Calls a native function, placing keyword arguments at their parameters.
    pub fn call_native(
        &mut self,
        native: &'static Native,
        args: &[Value],
        keywords: Vec<(String, Value)>,
    ) -> Result {
        let params = native.params;
        if !native.variadic && keywords.is_empty() {
            if args.len() < native.required || args.len() > params.len() {
                return Err(native_arity(native, args.len()));
            }
            return (native.function)(self, args);
        }
        let mut slots = vec![Value::Undef; params.len()];
        let mut rest: &[Value] = &[];
        if native.variadic {
            rest = args;
        } else if args.len() > params.len() {
            return Err(native_arity(native, args.len()));
        } else {
            slots[..args.len()].clone_from_slice(args);
        }
        for (name, value) in keywords {
            let Some(index) = params.iter().position(|param| *param == name) else {
                return Err(type_error(format!(
                    "{}() got an unexpected keyword argument `{name}`",
                    native.name
                )));
            };
            if !matches!(slots[index], Value::Undef) {
                return Err(type_error(format!(
                    "{}() got multiple values for argument `{name}`",
                    native.name
                )));
            }
            slots[index] = value;
        }
        if slots[..native.required]
            .iter()
            .any(|slot| matches!(slot, Value::Undef))
        {
            return Err(native_arity(native, args.len()));
        }
        slots.extend_from_slice(rest);
        (native.function)(self, &slots)
    }

    /// Places arguments into parameter registers and checks their types.
    fn bind(
        function: &Function,
        args: Vec<Value>,
        keywords: Vec<(String, Value)>,
    ) -> Result<Vec<Value>> {
        let code = &function.code;
        let params = &code.linked.chunk.params;
        let given = args.len() + keywords.len();
        let mut locals = vec![Value::Undef; params.len()];
        let mut args = args.into_iter();
        for (slot, param) in locals.iter_mut().zip(params) {
            match param.kind {
                ParamKind::Normal => {
                    if let Some(value) = args.next() {
                        *slot = value;
                    }
                }
                ParamKind::Star => *slot = Value::tuple(args.by_ref().collect()),
                ParamKind::DoubleStar => *slot = Value::dict(Dict::default()),
                ParamKind::KeywordOnly => {}
            }
        }
        if args.next().is_some() {
            return Err(arity(format!(
                "{}() takes {} arguments, got {given}",
                code.name(),
                params.len()
            )));
        }
        for (name, value) in keywords {
            let position = params.iter().position(|param| {
                param.name == name
                    && matches!(param.kind, ParamKind::Normal | ParamKind::KeywordOnly)
            });
            if let Some(position) = position {
                if !matches!(locals[position], Value::Undef) {
                    return Err(type_error(format!(
                        "{}() got multiple values for argument `{name}`",
                        code.name()
                    )));
                }
                locals[position] = value;
            } else if let Some(Value::Dict(extra)) = locals.last()
                && params
                    .last()
                    .is_some_and(|param| param.kind == ParamKind::DoubleStar)
            {
                extra.borrow_mut().insert_str(&name, value);
            } else {
                return Err(type_error(format!(
                    "{}() got an unexpected keyword argument `{name}`",
                    code.name()
                )));
            }
        }
        let defaults = function.defaults.borrow();
        for (slot, param) in locals.iter_mut().zip(params) {
            if matches!(slot, Value::Undef) {
                let Some(default) = param
                    .default
                    .and_then(|index| defaults.get(usize::from(index)))
                else {
                    return Err(arity(format!(
                        "{}() is missing argument `{}`",
                        code.name(),
                        param.name
                    )));
                };
                *slot = default.clone();
            }
        }
        drop(defaults);
        if code.typed {
            check_params(code, &locals)?;
        }
        Ok(locals)
    }

    /// Finds a method for a call and remembers it in the cache.
    fn method(
        &mut self,
        receiver: &Value,
        name: Sym,
        cache: Option<&RefCell<AttrCache>>,
    ) -> Result<Target> {
        if let Value::Instance(instance) = receiver {
            if let Some(value) = instance.field(name) {
                return Ok(Target::Plain(value));
            }
            if let Some(Value::Function(function)) = instance.class.lookup_sym(name) {
                if let Some(cache) = cache {
                    *cache.borrow_mut() = AttrCache {
                        class: instance.class.id,
                        version: self.class_version,
                        found: Found::Function(Rc::clone(&function)),
                    };
                }
                return Ok(Target::Bound(Value::Function(function)));
            }
            return self.get_attr(receiver, name).map(Target::Plain);
        }
        let kind = receiver.builtin_type();
        if let Some(native) = find_method(kind, name.as_str()) {
            if let Some(cache) = cache {
                *cache.borrow_mut() = AttrCache {
                    class: kind as u32,
                    version: self.class_version,
                    found: Found::Native(native),
                };
            }
            return Ok(Target::Bound(Value::Native(native)));
        }
        self.get_attr(receiver, name).map(Target::Plain)
    }

    // The instruction loop ---------------------------------------------------------------------

    /// Continues a parked fiber with the awaited result.
    pub fn resume(&mut self, fiber: &mut Fiber, result: Result) -> Result<Step> {
        match result {
            Ok(value) => {
                let register = fiber.awaiting;
                fiber.registers[register] = value;
                self.run(fiber, None)
            }
            Err(raised) => self.run(fiber, Some(raised)),
        }
    }

    /// Runs a fiber until its first call returns or it has to wait.
    pub fn run(&mut self, fiber: &mut Fiber, mut raised: Option<Box<Raise>>) -> Result<Step> {
        'frame: loop {
            if let Some(error) = raised.take() {
                self.unwind(fiber, error)?;
            }
            let current = fiber.frames.len() - 1;
            let frame = &fiber.frames[current];
            let function = Rc::clone(&frame.function);
            let base = frame.base;
            let mut ip = frame.ip;
            let code = &*function.code;
            let ops = &*code.ops;
            let size = code.registers;
            let regs = &mut fiber.registers[base..base + size];

            /// Register operand.
            macro_rules! reg {
                ($index:expr) => {
                    regs[$index as usize]
                };
            }
            /// Unwraps a result or raises in the current frame.
            macro_rules! attempt {
                ($result:expr) => {
                    match $result {
                        Ok(value) => value,
                        Err(error) => {
                            fiber.frames[current].ip = ip;
                            raised = Some(error);
                            continue 'frame;
                        }
                    }
                };
            }
            /// Calls a user function whose arguments already sit in registers.
            macro_rules! enter {
                ($function:expr, $start:expr, $target:expr, $instance:expr) => {{
                    let function = $function;
                    fiber.frames[current].ip = ip;
                    raised = fiber
                        .push(function, base + $start, base + $target, $instance)
                        .err();
                    continue 'frame;
                }};
            }
            /// Finishes a call that was prepared on the slow path.
            macro_rules! finish_call {
                ($prepared:expr, $target:expr) => {
                    match attempt!($prepared) {
                        Prepared::Value(value) => put(&mut reg!($target), value),
                        Prepared::Frame(function, locals, instance) => {
                            fiber.frames[current].ip = ip;
                            // New frames start after the registers of this one.
                            let start = base + size;
                            let target = base + $target as usize;
                            raised = fiber.push(function, start, target, instance).err();
                            if raised.is_none() {
                                for (slot, value) in fiber.registers[start..].iter_mut().zip(locals)
                                {
                                    *slot = value;
                                }
                            }
                            continue 'frame;
                        }
                    }
                };
            }
            /// Arithmetic with a fast path for equal number types.
            macro_rules! arithmetic {
                ($dst:expr, $a:expr, $b:expr, $checked:ident, $op:tt, $kind:expr) => {{
                    let value = match (&reg!($a), &reg!($b)) {
                        (Value::Int(a), Value::Int(b)) if let Some(value) = a.$checked(*b) => {
                            Value::Int(value)
                        }
                        (Value::Float(a), Value::Float(b)) => Value::Float(a $op b),
                        (a, b) => attempt!(self.binary($kind, a, b)),
                    };
                    put(&mut reg!($dst), value);
                }};
            }
            /// Skips the next jump when the comparison holds, otherwise takes it.
            macro_rules! branch {
                ($holds:expr) => {
                    if $holds {
                        ip += 1;
                    } else if let Op::Jump(target) = ops[ip] {
                        ip = target as usize;
                    }
                };
            }
            macro_rules! compare {
                ($a:expr, $b:expr, $op:tt, $kind:expr) => {{
                    let holds = match (&reg!($a), &reg!($b)) {
                        (Value::Int(a), Value::Int(b)) => a $op b,
                        (Value::Float(a), Value::Float(b)) => a $op b,
                        (a, b) => attempt!(self.compare($kind, a, b)),
                    };
                    branch!(holds);
                }};
            }
            macro_rules! compare_int {
                ($a:expr, $b:expr, $op:tt, $kind:expr) => {{
                    let holds = match &reg!($a) {
                        Value::Int(a) => *a $op i64::from($b),
                        a => attempt!(self.compare($kind, a, &Value::Int(i64::from($b)))),
                    };
                    branch!(holds);
                }};
            }

            loop {
                let op = ops[ip];
                ip += 1;
                match op {
                    Op::Move(dst, src) => {
                        let value = reg!(src).copied();
                        put(&mut reg!(dst), value);
                    }
                    Op::LoadConst(dst, index) => {
                        put(&mut reg!(dst), code.constants[usize::from(index)].copied());
                    }
                    Op::LoadInt(dst, value) => put(&mut reg!(dst), Value::Int(i64::from(value))),
                    Op::LoadGlobal(dst, slot) => {
                        let value = self.globals[slot as usize].copied();
                        if matches!(value, Value::Undef) {
                            attempt!(Err(undefined(self.global_names[slot as usize].as_str())));
                        }
                        put(&mut reg!(dst), value);
                    }
                    Op::StoreGlobal(src, slot) => {
                        let value = reg!(src).clone();
                        if !matches!(value, Value::Undef) {
                            self.globals[slot as usize] = value;
                        }
                    }
                    Op::CheckLocal(src, name) => {
                        if matches!(reg!(src), Value::Undef) {
                            attempt!(Err(undefined(code.names[usize::from(name)].as_str())));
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
                            attempt!(Err(unset_cell(code, ip)));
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
                            attempt!(Err(unset_cell(code, ip)));
                        }
                        put(&mut reg!(dst), value);
                    }
                    Op::StoreFree(index, src) => {
                        let old = function.cells[usize::from(index)].replace(reg!(src).clone());
                        drop(old);
                    }
                    Op::Add(dst, a, b) => {
                        arithmetic!(dst, a, b, checked_add, +, BinaryOp::Add);
                    }
                    Op::Sub(dst, a, b) => {
                        arithmetic!(dst, a, b, checked_sub, -, BinaryOp::Sub);
                    }
                    Op::Mul(dst, a, b) => {
                        arithmetic!(dst, a, b, checked_mul, *, BinaryOp::Mul);
                    }
                    Op::AddInt(dst, a, b) => {
                        let value = match &reg!(a) {
                            Value::Int(a) if let Some(value) = a.checked_add(i64::from(b)) => {
                                Value::Int(value)
                            }
                            a => attempt!(self.binary(BinaryOp::Add, a, &Value::Int(i64::from(b)))),
                        };
                        put(&mut reg!(dst), value);
                    }
                    Op::SubInt(dst, a, b) => {
                        let value = match &reg!(a) {
                            Value::Int(a) if let Some(value) = a.checked_sub(i64::from(b)) => {
                                Value::Int(value)
                            }
                            a => attempt!(self.binary(BinaryOp::Sub, a, &Value::Int(i64::from(b)))),
                        };
                        put(&mut reg!(dst), value);
                    }
                    Op::AddAssign(dst, src) => match (&reg!(dst), &reg!(src)) {
                        (Value::Int(a), Value::Int(b)) if let Some(sum) = a.checked_add(*b) => {
                            put(&mut reg!(dst), Value::Int(sum));
                        }
                        (Value::Float(a), Value::Float(b)) => {
                            let sum = a + b;
                            put(&mut reg!(dst), Value::Float(sum));
                        }
                        (_, value) => {
                            let value = value.clone();
                            let mut target = std::mem::take(&mut reg!(dst));
                            let result = self.add_assign(&mut target, &value);
                            put(&mut reg!(dst), target);
                            attempt!(result);
                        }
                    },
                    Op::Binary(op, dst, a, b) => {
                        let value = attempt!(self.binary(op, &reg!(a), &reg!(b)));
                        put(&mut reg!(dst), value);
                    }
                    Op::Unary(op, dst, a) => {
                        let value = attempt!(self.unary(op, &reg!(a)));
                        put(&mut reg!(dst), value);
                    }
                    Op::Jump(target) => ip = target as usize,
                    Op::JumpIfFalse(src, target) => {
                        let truth = match &reg!(src) {
                            Value::Bool(value) => *value,
                            value => attempt!(self.truthy(value)),
                        };
                        if !truth {
                            ip = target as usize;
                        }
                    }
                    Op::JumpIfTrue(src, target) => {
                        let truth = match &reg!(src) {
                            Value::Bool(value) => *value,
                            value => attempt!(self.truthy(value)),
                        };
                        if truth {
                            ip = target as usize;
                        }
                    }
                    Op::IfLt(a, b) => compare!(a, b, <, BinaryOp::Lt),
                    Op::IfLe(a, b) => compare!(a, b, <=, BinaryOp::LtEq),
                    Op::IfEq(a, b) => compare!(a, b, ==, BinaryOp::Eq),
                    Op::IfNe(a, b) => compare!(a, b, !=, BinaryOp::NotEq),
                    Op::IfLtInt(a, b) => compare_int!(a, b, <, BinaryOp::Lt),
                    Op::IfLeInt(a, b) => compare_int!(a, b, <=, BinaryOp::LtEq),
                    Op::IfGtInt(a, b) => compare_int!(a, b, >, BinaryOp::Gt),
                    Op::IfGeInt(a, b) => compare_int!(a, b, >=, BinaryOp::GtEq),
                    Op::IfEqInt(a, b) => compare_int!(a, b, ==, BinaryOp::Eq),
                    Op::IfNeInt(a, b) => compare_int!(a, b, !=, BinaryOp::NotEq),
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
                        put(&mut reg!(dst), attempt!(make_set(items)));
                    }
                    Op::MakeDict(dst, start, count) => {
                        let items = take_range(regs, start, usize::from(count) * 2);
                        put(&mut reg!(dst), attempt!(make_dict(items)));
                    }
                    Op::Append(dst, src) => {
                        let value = reg!(src).clone();
                        match &reg!(dst) {
                            Value::List(items) => items.borrow_mut().push(value),
                            Value::Set(items) => {
                                let added = items.borrow_mut().insert(value, Value::None);
                                attempt!(added);
                            }
                            _ => {}
                        }
                    }
                    Op::DictSet(dst, key, value) => {
                        if let Value::Dict(items) = &reg!(dst) {
                            let added = items
                                .borrow_mut()
                                .insert(reg!(key).clone(), reg!(value).clone());
                            attempt!(added);
                        }
                    }
                    Op::Extend(dst, src) => {
                        attempt!(self.extend_arguments(&reg!(dst), &reg!(src)));
                    }
                    Op::Index(dst, target, index) => {
                        let value = match (&reg!(target), &reg!(index)) {
                            (Value::List(items), Value::Int(index))
                                if let Ok(index) = usize::try_from(*index)
                                    && let Some(value) = items.borrow().get(index) =>
                            {
                                value.clone()
                            }
                            (target, index) => attempt!(self.index(target, index)),
                        };
                        put(&mut reg!(dst), value);
                    }
                    Op::SetIndex(target, index, value) => {
                        attempt!(self.set_index(&reg!(target), &reg!(index), &reg!(value)));
                    }
                    Op::DelIndex(target, index) => {
                        attempt!(self.del_index(&reg!(target), &reg!(index)));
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
                        let value = match &reg!(src) {
                            Value::Instance(instance)
                                if let Some(value) =
                                    cached_field(&cache.borrow(), instance, self.class_version) =>
                            {
                                value
                            }
                            value => {
                                let name = code.names[usize::from(name)];
                                if let Value::Instance(instance) = value
                                    && let Some(slot) = instance.class.layout.borrow().slot(name)
                                {
                                    *cache.borrow_mut() = AttrCache {
                                        class: instance.class.id,
                                        version: self.class_version,
                                        found: Found::Field(slot),
                                    };
                                }
                                attempt!(self.get_attr(value, name))
                            }
                        };
                        put(&mut reg!(dst), value);
                    }
                    Op::SetAttr(target, name, value) => {
                        let cache = &code.caches[usize::from(name)];
                        let value = reg!(value).clone();
                        if let Value::Instance(instance) = &reg!(target) {
                            let slot = {
                                let cache = cache.borrow();
                                match cache.found {
                                    Found::Field(slot)
                                        if cache.class == instance.class.id
                                            && cache.version == self.class_version =>
                                    {
                                        Some(slot)
                                    }
                                    _ => None,
                                }
                            };
                            if let Some(slot) = slot {
                                instance.set_field_at(slot, value);
                                continue;
                            }
                        }
                        let name = code.names[usize::from(name)];
                        let target = reg!(target).clone();
                        let slot = attempt!(self.set_attr(&target, name, value));
                        if let (Value::Instance(instance), Some(slot)) = (&target, slot) {
                            *cache.borrow_mut() = AttrCache {
                                class: instance.class.id,
                                version: self.class_version,
                                found: Found::Field(slot),
                            };
                        }
                    }
                    Op::DelAttr(target, name) => {
                        let name = code.names[usize::from(name)];
                        attempt!(Self::del_attr(&reg!(target), name));
                    }
                    Op::GetIter(dst, src) => {
                        let value = attempt!(self.get_iter(&reg!(src)));
                        put(&mut reg!(dst), value);
                    }
                    Op::ForIter(iterator, dst) => {
                        let Value::Iter(iterator) = &reg!(iterator) else {
                            attempt!(Err(type_error("expected an iterator")));
                            continue;
                        };
                        let quick = match iterator.try_borrow_mut().as_deref_mut() {
                            Ok(Iter::Range {
                                next,
                                remaining,
                                step,
                            }) => {
                                let value = *next;
                                if *remaining > 0 {
                                    *remaining -= 1;
                                    *next = next.wrapping_add(*step);
                                    Some(Some(Value::Int(value)))
                                } else {
                                    Some(None)
                                }
                            }
                            Ok(Iter::List(items, index)) => {
                                let item = items.borrow().get(*index).cloned();
                                *index += usize::from(item.is_some());
                                Some(item)
                            }
                            _ => None,
                        };
                        let item = if let Some(item) = quick {
                            Ok(item)
                        } else {
                            let iterator = Rc::clone(iterator);
                            self.next(&iterator)
                        };
                        if let Some(item) = attempt!(item) {
                            put(&mut reg!(dst), item);
                            ip += 1;
                        }
                    }
                    Op::Unpack(src, start, count) => {
                        let value = reg!(src).clone();
                        let items = attempt!(self.unpack(&value, usize::from(count)));
                        for (offset, item) in (usize::from(start)..).zip(items) {
                            regs[offset] = item;
                        }
                    }
                    Op::Call(start, count) => {
                        let first = usize::from(start) + 1;
                        let count = usize::from(count);
                        match &reg!(start) {
                            Value::Function(callee)
                                if callee.code.positional && callee.code.arity == count =>
                            {
                                let callee = Rc::clone(callee);
                                let general = matches!(*callee.code.plan.borrow(), Plan::General);
                                if !general
                                    && regs[first..first + count]
                                        .iter()
                                        .all(|arg| matches!(arg, Value::Int(_)))
                                    && let Some(value) = unboxed::call(
                                        &self.globals,
                                        &callee.code,
                                        &regs[first..first + count],
                                        &mut self.integers,
                                    )
                                {
                                    put(&mut reg!(start), value);
                                    continue;
                                }
                                if callee.code.typed {
                                    attempt!(check_params(
                                        &callee.code,
                                        &regs[first..first + count]
                                    ));
                                }
                                enter!(callee, first, usize::from(start), None);
                            }
                            Value::Native(native) => {
                                let native = *native;
                                self.in_async = code.linked.chunk.is_async;
                                let args = &regs[first..first + count];
                                let value = attempt!(self.call_native(native, args, Vec::new()));
                                put(&mut reg!(start), value);
                            }
                            Value::Class(class)
                                if !class.is_exception
                                    && let Some(Value::Function(init)) =
                                        class.lookup_sym(self.init)
                                    && init.code.positional
                                    && init.code.arity == count + 1 =>
                            {
                                let instance =
                                    Value::Instance(Rc::new(Instance::new(Rc::clone(class))));
                                if init.code.typed {
                                    attempt!(check_rest(&init.code, &regs[first..first + count]));
                                }
                                put(&mut reg!(start), instance.clone());
                                enter!(
                                    init,
                                    usize::from(start),
                                    usize::from(start),
                                    Some(instance)
                                );
                            }
                            callee => {
                                let callee = callee.clone();
                                let args = take_range(regs, start + 1, count);
                                finish_call!(self.prepare(&callee, args, Vec::new()), start);
                            }
                        }
                    }
                    Op::CallMethod(start, name, count) => {
                        let first = usize::from(start);
                        let count = usize::from(count);
                        let cache = &code.caches[usize::from(name)];
                        let found =
                            cached_method(&cache.borrow(), &reg!(start), self.class_version);
                        let target = match found {
                            Some(target) => target,
                            None => attempt!(self.method(
                                &reg!(start),
                                code.names[usize::from(name)],
                                Some(cache)
                            )),
                        };
                        match target {
                            Target::Bound(Value::Function(callee))
                                if callee.code.positional && callee.code.arity == count + 1 =>
                            {
                                if callee.code.typed {
                                    attempt!(check_params(
                                        &callee.code,
                                        &regs[first..=first + count]
                                    ));
                                }
                                enter!(callee, first, first, None);
                            }
                            Target::Bound(Value::Native(native)) => {
                                let args = &regs[first..=first + count];
                                let value = attempt!(self.call_native(native, args, Vec::new()));
                                put(&mut reg!(start), value);
                            }
                            Target::Bound(callee) => {
                                let args = take_range(regs, start, count + 1);
                                finish_call!(self.prepare(&callee, args, Vec::new()), start);
                            }
                            Target::Plain(callee) => {
                                let args = take_range(regs, start + 1, count);
                                self.in_async = code.linked.chunk.is_async;
                                finish_call!(self.prepare(&callee, args, Vec::new()), start);
                            }
                        }
                    }
                    Op::CallKeywords(start, count, names) => {
                        let callee = reg!(start).clone();
                        let names = &code.linked.chunk.keywords[usize::from(names)];
                        let mut args = take_range(regs, start + 1, usize::from(count));
                        let values = args.split_off(args.len() - names.len());
                        let keywords = names.iter().cloned().zip(values).collect();
                        self.in_async = code.linked.chunk.is_async;
                        finish_call!(self.prepare(&callee, args, keywords), start);
                    }
                    Op::CallSpread(start) => {
                        let callee = reg!(start).clone();
                        let (args, keywords) = attempt!(spread(&reg!(start + 1), &reg!(start + 2)));
                        self.in_async = code.linked.chunk.is_async;
                        finish_call!(self.prepare(&callee, args, keywords), start);
                    }
                    Op::Return(_) | Op::ReturnNone => {
                        let value = match op {
                            Op::Return(src) => std::mem::take(&mut reg!(src)),
                            _ => Value::None,
                        };
                        // Frames share registers, so a finished one must not keep values alive.
                        for slot in regs.iter_mut() {
                            put(slot, Value::Undef);
                        }
                        let Some(frame) = fiber.frames.pop() else {
                            return Ok(Step::Done(value));
                        };
                        let value = frame.instance.unwrap_or(value);
                        if fiber.frames.is_empty() {
                            return Ok(Step::Done(value));
                        }
                        fiber.registers[frame.target] = value;
                        continue 'frame;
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
                                Capture::Free(index) => {
                                    Rc::clone(&function.cells[usize::from(index)])
                                }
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
                        let count = match ops[ip] {
                            Op::Arity(count) => usize::from(count),
                            _ => 0,
                        };
                        ip += 1;
                        let bases = take_range(regs, start, count);
                        let name = code.names[usize::from(name)].as_str();
                        put(
                            &mut reg!(dst),
                            Value::Class(attempt!(self.make_class(name, &bases))),
                        );
                    }
                    Op::Arity(_) => {}
                    Op::SetMember(target, name, value) => {
                        if let Value::Class(class) = &reg!(target) {
                            let name = code.names[usize::from(name)];
                            self.set_member(class, name, reg!(value).clone());
                        }
                    }
                    Op::Super(dst, src) => {
                        let owner = function
                            .owner
                            .borrow()
                            .as_ref()
                            .and_then(std::rc::Weak::upgrade);
                        let Some(owner) = owner else {
                            attempt!(Err(raise(
                                "RuntimeError",
                                "super() must be used directly inside a method"
                            )));
                            continue;
                        };
                        let receiver = reg!(src).clone();
                        reg!(dst) = Value::Super(Rc::new(Super { receiver, owner }));
                    }
                    Op::PushHandler(register, target) => fiber.handlers.push(Handler {
                        frame: current,
                        target: target as usize,
                        register: base + usize::from(register),
                    }),
                    Op::PopHandler => {
                        fiber.handlers.pop();
                    }
                    Op::Raise(src) => {
                        let value = reg!(src).clone();
                        attempt!(Err(self.raise_value(value)));
                    }
                    Op::Reraise(src) => {
                        let value = reg!(src).clone();
                        let mut error = Raise::object(value.clone());
                        if let Value::Instance(instance) = &value {
                            error.origin = instance.origin.borrow().as_deref().cloned();
                        }
                        attempt!(Err(error));
                    }
                    Op::RaiseNothing => {
                        attempt!(Err(raise(
                            "RuntimeError",
                            "no active exception to raise again"
                        )));
                    }
                    Op::RaiseAssert(src) => {
                        let text = attempt!(self.str(&reg!(src)));
                        attempt!(Err(raise("AssertionError", text)));
                    }
                    Op::MatchException(dst, exception, expected) => {
                        let matched =
                            attempt!(Self::exception_matches(&reg!(exception), &reg!(expected)));
                        put(&mut reg!(dst), Value::Bool(matched));
                    }
                    Op::Cast(src, index) => {
                        let ty = &code.linked.chunk.types[usize::from(index)];
                        if !matches_type(&reg!(src), ty) {
                            attempt!(Err(wrong_type(ty, &reg!(src))));
                        }
                    }
                    Op::Import(dst, name) => {
                        let name = code.names[usize::from(name)].as_str();
                        let module = attempt!(self.import(name));
                        put(&mut reg!(dst), module);
                    }
                    Op::ImportFrom(dst, module, name) => {
                        let module_name = code.names[usize::from(module)].as_str();
                        let name = code.names[usize::from(name)];
                        let module = attempt!(self.import(module_name));
                        let value = attempt!(self.get_attr(&module, name).map_err(|_| {
                            raise(
                                "ImportError",
                                format!(
                                    "cannot import name `{}` from `{module_name}`",
                                    name.as_str()
                                ),
                            )
                        }));
                        put(&mut reg!(dst), value);
                    }
                    Op::Format(repr, dst, src, spec) => {
                        let value = &reg!(src);
                        let text = match value {
                            Value::Str(_) if !repr && spec == NO_NAME => value.clone(),
                            value => {
                                let spec = match code.linked.chunk.constants.get(usize::from(spec))
                                {
                                    Some(Constant::String(spec)) => spec.as_str(),
                                    _ => "",
                                };
                                Value::str(attempt!(self.format(value, repr, spec)))
                            }
                        };
                        put(&mut reg!(dst), text);
                    }
                    Op::Concat(dst, start, count) => {
                        let start = usize::from(start);
                        let parts = &regs[start..start + usize::from(count)];
                        let mut text = String::new();
                        for part in parts {
                            match part {
                                Value::Str(part) => text.push_str(part),
                                Value::Int(number) => {
                                    let _ = write!(text, "{number}");
                                }
                                part => text.push_str(&attempt!(self.format(part, false, ""))),
                            }
                        }
                        put(&mut reg!(dst), Value::str(text));
                    }
                    Op::Await(dst, src) => {
                        let value = reg!(src).clone();
                        let Some(pending) = http::take_pending(&value) else {
                            put(&mut reg!(dst), value);
                            continue;
                        };
                        if fiber.can_park {
                            fiber.awaiting = base + usize::from(dst);
                            fiber.frames[current].ip = ip;
                            return Ok(Step::Parked(pending));
                        }
                        self.output.flush();
                        let finished = attempt!(http::finish(pending));
                        put(&mut reg!(dst), finished.into_value());
                    }
                    Op::Echo(src) => {
                        if !matches!(reg!(src), Value::None) {
                            let text = attempt!(self.repr(&reg!(src)));
                            self.output.write(&text);
                            self.output.write("\n");
                        }
                    }
                }
            }
        }
    }

    /// Moves control to the innermost handler, or fails when there is none.
    fn unwind(&self, fiber: &mut Fiber, mut error: Box<Raise>) -> Result<()> {
        if error.origin.is_none() {
            error.origin = fiber.frames.last().map(location);
        }
        let Some(handler) = fiber.handlers.pop() else {
            error.trace.extend(fiber.frames.iter().rev().map(location));
            return Err(error);
        };
        fiber.frames.truncate(handler.frame + 1);
        let frame = &mut fiber.frames[handler.frame];
        frame.ip = handler.target;
        let end = frame.base + frame.function.code.registers;
        for slot in &mut fiber.registers[end..] {
            *slot = Value::Undef;
        }
        let exception = self.exception_object(*error);
        fiber.registers[handler.register] = exception;
        Ok(())
    }

    fn format(&mut self, value: &Value, repr: bool, spec: &str) -> Result<String> {
        if repr {
            let text = self.repr(value)?;
            return format_value(&Value::None, &text, spec);
        }
        if let Value::Instance(instance) = value
            && let Some(function) = instance.class.lookup("__format__")
        {
            let text = self.call(&function, vec![value.clone(), Value::str(spec)])?;
            return self.str(&text);
        }
        let text = if matches!(value, Value::Int(_) | Value::Float(_)) && !spec.is_empty() {
            String::new()
        } else {
            self.str(value)?
        };
        format_value(value, &text, spec)
    }

    fn extend_arguments(&mut self, target: &Value, source: &Value) -> Result<()> {
        match target {
            Value::List(items) => {
                let added = self.collect(source)?;
                items.borrow_mut().extend(added);
            }
            Value::Dict(items) => {
                let Value::Dict(source) = source else {
                    return Err(type_error(format!(
                        "`**` expects a dict, found `{}`",
                        source.type_name()
                    )));
                };
                let added: Vec<_> = source
                    .borrow()
                    .iter()
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect();
                for (key, value) in added {
                    items.borrow_mut().insert(key, value)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Module object for a namespace.
    pub fn user_module(name: &str, namespace: usize) -> Value {
        Value::Module(Rc::new(ModuleObject {
            name: name.to_string(),
            kind: crate::value::ModuleKind::User(namespace),
        }))
    }
}

impl Fiber {
    #[inline]
    fn push(
        &mut self,
        function: Rc<Function>,
        base: usize,
        target: usize,
        instance: Option<Value>,
    ) -> Result<()> {
        if self.frames.len() >= MAX_FRAMES {
            return Err(raise("RecursionError", "maximum recursion depth exceeded"));
        }
        let end = base + function.code.registers;
        if self.registers.len() < end {
            self.registers.resize(end.max(64) * 2, Value::Undef);
        }
        // The caller may have used these registers as temporaries, and a variable that was
        // never set has to be recognizable.
        for slot in &mut self.registers[base + function.code.arity..base + function.code.locals] {
            put(slot, Value::Undef);
        }
        self.frames.push(Frame {
            function,
            ip: 0,
            base,
            target,
            instance,
        });
        Ok(())
    }

    fn reset(&mut self) {
        self.frames.clear();
        self.handlers.clear();
        self.registers.fill_with(Value::default);
        self.can_park = false;
    }
}

/// Writes a register. Numbers need no cleanup, so replacing one skips the drop code.
#[inline]
fn put(slot: &mut Value, value: Value) {
    let old = std::mem::replace(slot, value);
    if old.is_plain() {
        std::mem::forget(old);
    }
}

fn location(frame: &Frame) -> Location {
    let code = &frame.function.code;
    let chunk = &code.linked.chunk;
    Location {
        function: code.name().to_string(),
        source: Arc::clone(&chunk.source),
        span: chunk
            .spans
            .get(frame.ip.saturating_sub(1))
            .copied()
            .unwrap_or_default(),
    }
}

/// Lookup order of ancestors: depth first, with shared bases after all of their children.
fn linearize(bases: &[Rc<Class>]) -> Vec<Rc<Class>> {
    let mut all: Vec<Rc<Class>> = Vec::new();
    for base in bases {
        all.push(Rc::clone(base));
        all.extend(base.ancestors.iter().cloned());
    }
    let mut out: Vec<Rc<Class>> = Vec::new();
    for (index, class) in all.iter().enumerate() {
        // Keep the last occurrence, so that `object`-like shared bases come last.
        if !all[index + 1..].iter().any(|later| later.id == class.id) {
            out.push(Rc::clone(class));
        }
    }
    out
}

fn cached_field(cache: &AttrCache, instance: &Instance, version: u32) -> Option<Value> {
    match cache.found {
        Found::Field(slot) if cache.class == instance.class.id && cache.version == version => {
            instance.field_at(slot)
        }
        _ => None,
    }
}

fn cached_method(cache: &AttrCache, receiver: &Value, version: u32) -> Option<Target> {
    if cache.version != version {
        return None;
    }
    match (&cache.found, receiver) {
        (Found::Function(function), Value::Instance(instance))
            if cache.class == instance.class.id =>
        {
            Some(Target::Bound(Value::Function(Rc::clone(function))))
        }
        (Found::Native(native), receiver) if cache.class == receiver.builtin_type() as u32 => {
            Some(Target::Bound(Value::Native(native)))
        }
        _ => None,
    }
}

fn take_range(regs: &mut [Value], start: u16, count: usize) -> Vec<Value> {
    let start = usize::from(start);
    regs[start..start + count]
        .iter_mut()
        .map(std::mem::take)
        .collect()
}

fn make_set(items: Vec<Value>) -> Result {
    let mut set = Dict::with_capacity(items.len());
    for item in items {
        set.insert(item, Value::None)?;
    }
    Ok(Value::set(set))
}

fn make_dict(items: Vec<Value>) -> Result {
    let mut dict = Dict::with_capacity(items.len() / 2);
    let mut items = items.into_iter();
    while let (Some(key), Some(value)) = (items.next(), items.next()) {
        dict.insert(key, value)?;
    }
    Ok(Value::dict(dict))
}

type Arguments = (Vec<Value>, Vec<(String, Value)>);

fn spread(args: &Value, keywords: &Value) -> Result<Arguments> {
    let args = match args {
        Value::List(items) => items.take(),
        _ => Vec::new(),
    };
    let mut named = Vec::new();
    if let Value::Dict(items) = keywords {
        for (key, value) in items.borrow().iter() {
            let Value::Str(name) = key else {
                return Err(type_error("keyword argument names must be strings"));
            };
            named.push((name.to_string(), value.clone()));
        }
    }
    Ok((args, named))
}

/// Returns whether a value satisfies an annotation.
pub fn matches_type(value: &Value, ty: &Type) -> bool {
    match (ty, value) {
        (Type::Any, _)
        | (Type::Int, Value::Int(_) | Value::Big(_))
        | (Type::Float, Value::Float(_))
        | (Type::Str, Value::Str(_))
        | (Type::Bool, Value::Bool(_))
        | (Type::None, Value::None)
        | (Type::List, Value::List(_))
        | (Type::Tuple, Value::Tuple(_))
        | (Type::Dict, Value::Dict(_))
        | (Type::Set, Value::Set(_)) => true,
        (Type::Class(name), Value::Instance(instance)) => instance.class.inherits_name(name),
        _ => false,
    }
}

fn check_params(code: &Code, args: &[Value]) -> Result<()> {
    for (param, value) in code.linked.chunk.params.iter().zip(args) {
        if matches!(param.kind, ParamKind::Normal | ParamKind::KeywordOnly)
            && !matches_type(value, &param.ty)
        {
            return Err(wrong_type(&param.ty, value));
        }
    }
    Ok(())
}

/// Checks constructor arguments, which follow the new instance.
fn check_rest(code: &Code, args: &[Value]) -> Result<()> {
    for (param, value) in code.linked.chunk.params.iter().skip(1).zip(args) {
        if !matches_type(value, &param.ty) {
            return Err(wrong_type(&param.ty, value));
        }
    }
    Ok(())
}

fn wrong_type(expected: &Type, value: &Value) -> Box<Raise> {
    raise_code(
        "TypeError",
        ErrorCode::RuntimeAnnotMismatch,
        format!(
            "expected `{}`, found `{}`",
            expected.name(),
            value.type_name()
        ),
    )
}

fn undefined(name: &str) -> Box<Raise> {
    raise("NameError", format!("undefined name `{name}`"))
}

/// A captured variable was read before it was set. The source text holds its name.
fn unset_cell(code: &Code, ip: usize) -> Box<Raise> {
    let chunk = &code.linked.chunk;
    let name = chunk
        .spans
        .get(ip - 1)
        .and_then(|span| chunk.source.source.get(span.range()))
        .unwrap_or("variable");
    undefined(name)
}

fn arity(message: String) -> Box<Raise> {
    raise_code("TypeError", ErrorCode::ArityMismatch, message)
}

fn native_arity(native: &Native, given: usize) -> Box<Raise> {
    let method = usize::from(native.params.first() == Some(&"self"));
    let least = native.required - method;
    let most = native.params.len() - method;
    let expected = if least == most {
        least.to_string()
    } else {
        format!("{least} to {most}")
    };
    arity(format!(
        "{}() takes {expected} arguments, got {}",
        native.name,
        given.saturating_sub(method)
    ))
}

fn not_callable(value: &Value) -> Box<Raise> {
    type_error(format!("`{}` is not callable", value.type_name()))
}

/// Function bound to a receiver.
pub fn bind_method(receiver: Value, function: Value) -> Value {
    Value::Method(Rc::new(Method { receiver, function }))
}

/// Iterator state of a range.
pub fn range_iter(range: &Range) -> Iter {
    Iter::Range {
        next: range.start,
        remaining: range.len(),
        step: range.step,
    }
}
