//! The interpreter: linking, the instruction loop, calls, and exception handling.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use rsl_bytecode::{BinaryOp, Chunk, Op, ParamKind, Type};
use rsl_diagnostics::ErrorCode;
use rsl_types::Project;

use crate::builtins;
use crate::dict::Dict;
use crate::error::{
    DETAILS, Location, Origin, Raise, Raised, Result, line_of, raise, raise_code, type_error,
};
use crate::format::format_value;
use crate::http::{self, Pending};
use crate::methods::find_method;
use crate::modules::Output;
use crate::shape::Plan;
use crate::value::{
    AttrCache, BuiltinType, Class, Code, Found, Function, Instance, Iter, Layout, Linked, Method,
    ModuleObject, Native, Range, Sym, SymMap, Value,
};

/// Calls that may be active in one fiber.
const MAX_FRAMES: usize = 10_000;
/// Longest remembered path of an exception.
const MAX_TRACE: usize = 32;
/// Native functions that may call back into the interpreter inside each other.
const MAX_DEPTH: usize = 150;
/// Class numbers below this belong to builtin types.
const FIRST_CLASS: u32 = 100;

/// Builds a value right in a register, like `put` but without a temporary.
///
/// The old value is dropped before the new one exists. Otherwise the compiler would have to
/// keep the new one in memory, ready to be dropped if the first drop panics.
macro_rules! place {
    ($slot:expr, $value:expr) => {{
        let slot: &mut Value = $slot;
        if !slot.is_plain() {
            $crate::interp::release(slot);
        }
        std::mem::forget(std::mem::replace(slot, $value));
    }};
}
pub(crate) use place;

/// Active call. Its function is kept in `Fiber::functions`, so that a frame is plain data.
#[derive(Clone, Copy)]
pub struct Frame {
    /// Next instruction.
    pub ip: u32,
    /// First register.
    pub base: u32,
    /// Register of the caller that receives the result.
    target: u32,
    /// A constructor call. Its result is the last of `Fiber::instances`.
    constructs: bool,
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
    pub registers: Vec<Value>,
    pub frames: Vec<Frame>,
    /// Functions of the active calls, one for each frame.
    pub functions: Vec<Rc<Function>>,
    /// Objects whose `__init__` runs, innermost last.
    instances: Vec<Value>,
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
    /// Full name of the module, which is its `__name__`.
    pub name: String,
    /// Package that relative imports start from.
    pub package: String,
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
    /// What the checker knows about files in `search_paths`.
    pub project: Option<Rc<Project>>,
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
    pub class_version: u32,
    /// How to build data classes from JSON, by class number.
    pub plans: HashMap<u32, Rc<Plan>>,
    depth: usize,
    spare: Vec<Fiber>,
    /// Registers of functions that run on plain integers.
    pub integers: Vec<i64>,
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
            project: None,
            builtins: SymMap::default(),
            exceptions: HashMap::new(),
            output,
            printing: Vec::new(),
            comparing: 0,
            codes: HashMap::new(),
            next_class: FIRST_CLASS,
            class_version: 1,
            plans: HashMap::new(),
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
    pub fn add_namespace(&mut self, name: &str, package: &str) -> usize {
        self.namespaces.push(Namespace {
            slots: SymMap::default(),
            name: name.to_string(),
            package: package.to_string(),
        });
        self.namespaces.len() - 1
    }

    /// Reads a global variable of a module.
    pub fn global(&self, namespace: usize, name: &str) -> Option<Value> {
        let slot = *self.namespaces[namespace].slots.get(&Sym::new(name))?;
        match &self.globals[slot as usize] {
            Value::Undef => None,
            value => Some(value.clone()),
        }
    }

    /// Lists the global variables of a module.
    pub fn globals_of(&self, namespace: usize) -> impl Iterator<Item = (&'static str, &Value)> {
        let slots = self.namespaces[namespace].slots.iter();
        slots.map(|(name, slot)| (name.as_str(), &self.globals[*slot as usize]))
    }

    /// Writes a global variable of a module.
    pub fn set_global(&mut self, namespace: usize, name: &str, value: Value) {
        let slot = self.slot(namespace, Sym::new(name));
        self.globals[slot as usize] = value;
    }

    fn slot(&mut self, namespace: usize, name: Sym) -> u32 {
        if let Some(slot) = self.namespaces[namespace].slots.get(&name) {
            return *slot;
        }
        let slot = u32::try_from(self.globals.len()).unwrap_or(u32::MAX);
        // A module name starts as the builtin, and an assignment replaces it.
        let value = match name.as_str() {
            "__name__" => Value::str(self.namespaces[namespace].name.as_str()),
            _ => self.builtins.get(&name).cloned().unwrap_or_default(),
        };
        self.globals.push(value);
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
            namespace,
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
            guarded: Cell::new(bases.iter().any(|base| base.guarded.get())),
            frozen: Cell::new(bases.iter().any(|base| base.frozen.get())),
            bases,
            members: RefCell::new(SymMap::default()),
            layout: RefCell::new(Layout::default()),
            fields: RefCell::new(Vec::new()),
            data: RefCell::new(None),
            namespace: Cell::new(0),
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

    /// Finds a class by the name that a field type of `owner` uses.
    pub fn class_for(&self, owner: &Rc<Class>, name: &str) -> Option<Rc<Class>> {
        if owner.name == name {
            return Some(Rc::clone(owner));
        }
        self.class_in(owner.namespace.get(), name)
    }

    /// Finds the class that a type name means inside a module.
    pub fn class_in(&self, namespace: usize, name: &str) -> Option<Rc<Class>> {
        let slot = self.class_slot(namespace, name);
        match slot.and_then(|slot| self.globals.get(slot as usize)) {
            Some(Value::Class(class)) => Some(Rc::clone(class)),
            _ => self.exceptions.get(name).cloned(),
        }
    }

    /// Finds the global variable that holds a class. An import may have renamed it.
    pub fn class_slot(&self, namespace: usize, name: &str) -> Option<u32> {
        let holds = |slot: u32| {
            let value = self.globals.get(slot as usize);
            matches!(value, Some(Value::Class(class)) if class.name == name)
        };
        let slots = &self.namespaces.get(namespace)?.slots;
        let direct = slots.get(&Sym::new(name)).copied();
        direct
            .filter(|slot| holds(*slot))
            .or_else(|| slots.values().copied().find(|slot| holds(*slot)))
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

    /// Removes a member that the class itself holds.
    pub fn remove_member(&mut self, class: &Class, name: Sym) {
        let old = class.members.borrow_mut().remove(&name);
        drop(old);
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
            instance.class.slot(name)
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
                let value = self.new_exception(kind, vec![Value::str(message)]);
                if let ("PostgresError", Value::Instance(instance)) = (kind, &value) {
                    for name in DETAILS {
                        let found = raised.details.iter().find(|(known, _)| *known == name);
                        let detail = found.map_or(Value::None, |(_, text)| Value::str(&**text));
                        instance.set_field(Sym::new(name), detail);
                    }
                }
                value
            }
        };
        if let Value::Instance(instance) = &value
            && let Some(location) = raised.origin
        {
            let trace = raised.trace;
            *instance.origin.borrow_mut() = Some(Box::new(Origin { location, trace }));
        }
        value
    }

    /// Text of an uncaught exception, such as `ValueError: bad input`.
    pub fn describe_raise(&mut self, raised: &Raise) -> String {
        match &raised.raised {
            Raised::Runtime { kind, message } if message.is_empty() => (*kind).to_string(),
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

    pub fn raise_value(&mut self, value: Value) -> Box<Raise> {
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

    pub fn exception_matches(exception: &Value, expected: &Value) -> Result<bool> {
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
        self.call_with(callee, args, Vec::new())
    }

    /// Calls a value with keyword arguments.
    pub fn call_with(
        &mut self,
        callee: &Value,
        args: Vec<Value>,
        keywords: Vec<(String, Value)>,
    ) -> Result {
        let prepared = self.prepare(callee, args, keywords)?;
        self.call_prepared(prepared)
    }

    /// Calls a method by name.
    pub fn call_method(&mut self, receiver: &Value, name: &str, mut args: Vec<Value>) -> Result {
        match self.method(receiver, Sym::new(name))? {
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
            let result = http::finish(pending).and_then(|finished| finished.into_value(self));
            step = self.resume(&mut fiber, result);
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
        fiber.push(function, 0, 0)?;
        if let Some(instance) = instance {
            fiber.construct(instance);
        }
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

    /// Calls a native function without keyword arguments.
    #[inline]
    pub fn call_positional(&mut self, native: &'static Native, args: &[Value]) -> Result {
        if native.variadic || args.len() < native.required || args.len() > native.params.len() {
            return self.call_native(native, args, Vec::new());
        }
        (native.function)(self, args)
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
        let collects = params.last() == Some(&KEYWORDS);
        let mut extra = Dict::default();
        for (name, value) in keywords {
            let Some(index) = params.iter().position(|param| *param == name) else {
                if collects {
                    extra.insert(Value::str(name), value)?;
                    continue;
                }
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
        if collects && let Some(slot) = slots.last_mut() {
            *slot = Value::dict(extra);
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

    /// Returns what a name meant for the class of `receiver` the last time.
    #[inline]
    pub fn cached(&self, cache: &AttrCache, receiver: &Value) -> Found {
        let class = match receiver {
            Value::Instance(instance) => instance.class.id,
            receiver => receiver.builtin_type() as u32,
        };
        cache.find(class, self.class_version)
    }

    /// Finds a method that depends only on the class of `receiver`, and remembers it.
    #[inline(never)]
    pub fn find_method(&self, cache: &AttrCache, receiver: &Value, name: Sym) -> Found {
        if let Value::Instance(instance) = receiver {
            // Another instance may hide the method behind a field of the same name.
            if instance.class.layout.borrow().slot(name).is_some() {
                return Found::Nothing;
            }
            let Some(Value::Function(function)) = instance.class.lookup_sym(name) else {
                return Found::Nothing;
            };
            cache.remember_function(instance.class.id, self.class_version, &function);
            return Found::Function;
        }
        let kind = receiver.builtin_type();
        let Some(native) = find_method(kind, name.as_str()) else {
            return Found::Nothing;
        };
        let found = match (kind, native.name) {
            (BuiltinType::List, "append") => Found::ListAppend,
            (BuiltinType::Dict, "get") => Found::DictGet,
            _ => Found::Native(native),
        };
        cache.remember(kind as u32, self.class_version, found);
        found
    }

    /// Finds the callee of a method call.
    fn method(&mut self, receiver: &Value, name: Sym) -> Result<Target> {
        if let Value::Instance(instance) = receiver {
            if let Some(value) = instance.field(name) {
                return Ok(Target::Plain(value));
            }
            if let Some(Value::Function(function)) = instance.class.lookup_sym(name) {
                return Ok(Target::Bound(Value::Function(function)));
            }
        } else if let Some(native) = find_method(receiver.builtin_type(), name.as_str()) {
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
            if let Err(error) = self.quick(fiber) {
                raised = Some(error);
                continue;
            }
            // The fast lane stopped at an instruction that needs the general path.
            let current = fiber.frames.len() - 1;
            let frame = fiber.frames[current];
            let function = Rc::clone(&fiber.functions[current]);
            let base = frame.base as usize;
            let mut ip = frame.ip as usize;
            let code = &*function.code;
            let ops = &*code.ops;
            let size = code.registers;
            let regs = &mut fiber.registers[base..base + size];
            let op = ops[ip];
            ip += 1;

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
                            fiber.frames[current].ip = ip as u32;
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
                    fiber.frames[current].ip = ip as u32;
                    raised = fiber.push(function, base + $start, base + $target).err();
                    if raised.is_none() {
                        fiber.construct($instance);
                    }
                    continue 'frame;
                }};
            }
            /// Finishes a call that was prepared on the slow path.
            macro_rules! finish_call {
                ($prepared:expr, $target:expr) => {
                    match attempt!($prepared) {
                        Prepared::Value(value) => put(&mut reg!($target), value),
                        Prepared::Frame(function, locals, instance) => {
                            fiber.frames[current].ip = ip as u32;
                            // New frames start after the registers of this one.
                            let start = base + size;
                            let target = base + $target as usize;
                            raised = fiber.push(function, start, target).err();
                            if raised.is_none() {
                                if let Some(instance) = instance {
                                    fiber.construct(instance);
                                }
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
            /// Takes the jump that follows the instruction, or skips it.
            macro_rules! jump_next {
                ($taken:expr) => {
                    if !$taken {
                        ip += 1;
                    } else if let Op::Jump(target) = ops[ip] {
                        ip = target as usize;
                    }
                };
            }
            macro_rules! compare {
                ($kind:expr, $a:expr, $b:expr) => {{
                    let holds = attempt!(self.compare($kind, &reg!($a), $b));
                    jump_next!(!holds);
                }};
            }
            /// Stores the next item into `$dst` and tells whether there was one.
            macro_rules! advance {
                ($iterator:expr, $dst:expr) => {{
                    let item = match &reg!($iterator) {
                        Value::Iter(iterator) => {
                            let iterator = Rc::clone(iterator);
                            attempt!(self.next(&iterator))
                        }
                        _ => None,
                    };
                    let found = item.is_some();
                    if let Some(item) = item {
                        put(&mut reg!($dst), item);
                    }
                    found
                }};
            }

            match op {
                Op::JumpIfFalse(src, target) => {
                    if !attempt!(self.truthy(&reg!(src))) {
                        ip = target as usize;
                    }
                }
                Op::JumpIfTrue(src, target) => {
                    if attempt!(self.truthy(&reg!(src))) {
                        ip = target as usize;
                    }
                }
                Op::IfLt(a, b) => compare!(BinaryOp::Lt, a, &reg!(b)),
                Op::IfLe(a, b) => compare!(BinaryOp::LtEq, a, &reg!(b)),
                Op::IfEq(a, b) => compare!(BinaryOp::Eq, a, &reg!(b)),
                Op::IfNe(a, b) => compare!(BinaryOp::NotEq, a, &reg!(b)),
                Op::IfLtInt(a, b) => compare!(BinaryOp::Lt, a, &Value::Int(b.into())),
                Op::IfLeInt(a, b) => compare!(BinaryOp::LtEq, a, &Value::Int(b.into())),
                Op::IfGtInt(a, b) => compare!(BinaryOp::Gt, a, &Value::Int(b.into())),
                Op::IfGeInt(a, b) => compare!(BinaryOp::GtEq, a, &Value::Int(b.into())),
                Op::IfEqInt(a, b) => compare!(BinaryOp::Eq, a, &Value::Int(b.into())),
                Op::IfNeInt(a, b) => compare!(BinaryOp::NotEq, a, &Value::Int(b.into())),
                Op::ForIter(iterator, dst) => jump_next!(!advance!(iterator, dst)),
                Op::ForNext(iterator, dst) => jump_next!(advance!(iterator, dst)),
                Op::Call(start, count) => {
                    let first = usize::from(start) + 1;
                    let count = usize::from(count);
                    match &reg!(start) {
                        Value::Class(class)
                            if !class.is_exception
                                && let Some(Value::Function(init)) =
                                    class.lookup_sym(self.init)
                                && init.code.exact == count + 1 =>
                        {
                            let instance =
                                Value::Instance(Rc::new(Instance::new(Rc::clone(class))));
                            if init.code.typed {
                                attempt!(check_rest(&init.code, &regs[first..first + count]));
                            }
                            put(&mut reg!(start), instance.clone());
                            enter!(init, usize::from(start), usize::from(start), instance);
                        }
                        callee => {
                            let callee = callee.clone();
                            let args = take_range(regs, start + 1, count);
                            finish_call!(self.prepare(&callee, args, Vec::new()), start);
                        }
                    }
                }
                Op::CallMethod(..) | Op::CallMethodOn(..) => {
                    let (start, receiver, name, count) = match op {
                        Op::CallMethodOn(count, start, receiver, name) => {
                            (start, receiver, name, usize::from(count))
                        }
                        Op::CallMethod(start, name, count) => {
                            (start, start, name, usize::from(count))
                        }
                        _ => continue,
                    };
                    if receiver != start {
                        let value = reg!(receiver).clone();
                        put(&mut reg!(start), value);
                    }
                    let name = code.names[usize::from(name)];
                    match attempt!(self.method(&reg!(start), name)) {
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
                    if current == 0 {
                        return Ok(Step::Done(fiber.leave(value)));
                    }
                    fiber.pop(value);
                    continue 'frame;
                }
                Op::PushHandler(register, target) => fiber.handlers.push(Handler {
                    frame: current,
                    target: target as usize,
                    register: base + usize::from(register),
                }),
                Op::PopHandler => {
                    fiber.handlers.pop();
                }
                Op::Context(dst, is_caller) => {
                    fiber.frames[current].ip = ip as u32;
                    let value = if is_caller {
                        fiber.caller()
                    } else {
                        fiber.handled()
                    };
                    fiber.registers[base + usize::from(dst)] = value;
                    continue;
                }
                Op::Await(dst, src) => {
                    let value = reg!(src).clone();
                    let Some(pending) = http::take_pending(&value) else {
                        put(&mut reg!(dst), value);
                        fiber.frames[current].ip = ip as u32;
                        continue;
                    };
                    if fiber.can_park {
                        fiber.awaiting = base + usize::from(dst);
                        fiber.frames[current].ip = ip as u32;
                        return Ok(Step::Parked(pending));
                    }
                    self.output.flush();
                    let finished = attempt!(http::finish(pending));
                    let value = attempt!(finished.into_value(self));
                    put(&mut reg!(dst), value);
                }
                op => attempt!(self.step(op, &function, regs, ip)),
            }
            fiber.frames[current].ip = ip as u32;
        }
    }

    /// Moves control to the innermost handler, or fails when there is none.
    fn unwind(&self, fiber: &mut Fiber, mut error: Box<Raise>) -> Result<()> {
        if error.origin.is_none() {
            error.origin = fiber.locations().find(|it| !it.is_generated());
        }
        let again = usize::from(std::mem::take(&mut error.again));
        let Some(handler) = fiber.handlers.pop() else {
            let places = fiber.locations().skip(again);
            error.trace.extend(places.filter(|it| !it.is_generated()));
            return Err(error);
        };
        // An exception that is raised again and again must not grow without end.
        let left = fiber.frames.len() - handler.frame;
        let room = MAX_TRACE.saturating_sub(error.trace.len());
        let places = fiber.locations().take(left).skip(again).take(room);
        error.trace.extend(places.filter(|it| !it.is_generated()));
        fiber.truncate(handler.frame + 1);
        let frame = &mut fiber.frames[handler.frame];
        frame.ip = handler.target as u32;
        let end = frame.base as usize + fiber.functions[handler.frame].code.registers;
        for slot in &mut fiber.registers[end..] {
            *slot = Value::Undef;
        }
        let exception = self.exception_object(*error);
        fiber.registers[handler.register] = exception;
        Ok(())
    }

    pub fn format(&mut self, value: &Value, repr: bool, spec: &str) -> Result<String> {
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
        if let Value::Moment(moment) = value
            && !spec.is_empty()
        {
            return moment.format(spec);
        }
        let text = if matches!(value, Value::Int(_) | Value::Float(_)) && !spec.is_empty() {
            String::new()
        } else {
            self.str(value)?
        };
        format_value(value, &text, spec)
    }

    pub fn extend_arguments(&mut self, target: &Value, source: &Value) -> Result<()> {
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
    /// Starts a call whose arguments sit at `base`.
    #[allow(clippy::inline_always)] // Part of every call. Outlined, it makes calls 30 % slower.
    #[inline(always)]
    pub fn push(&mut self, function: Rc<Function>, base: usize, target: usize) -> Result<()> {
        if self.frames.len() >= MAX_FRAMES {
            return Err(raise("RecursionError", "maximum recursion depth exceeded"));
        }
        let code = &function.code;
        let end = base + code.registers;
        if self.registers.len() < end {
            self.grow(end);
        }
        // The caller may have used these registers as temporaries, and a variable that was
        // never set has to be recognizable.
        for slot in &mut self.registers[base + code.arity..base + code.locals] {
            place!(slot, Value::Undef);
        }
        self.functions.push(function);
        self.frames.push(Frame {
            ip: 0,
            base: base as u32,
            target: target as u32,
            constructs: false,
        });
        Ok(())
    }

    #[cold]
    fn grow(&mut self, end: usize) {
        self.registers.resize(end.max(64) * 2, Value::Undef);
    }

    /// Makes the innermost call return `instance` instead of its own result.
    fn construct(&mut self, instance: Value) {
        if let Some(frame) = self.frames.last_mut() {
            frame.constructs = true;
            self.instances.push(instance);
        }
    }

    /// Ends the innermost call and returns its value.
    #[inline]
    fn leave(&mut self, value: Value) -> Value {
        match self.end() {
            Some(frame) if frame.constructs => self.instances.pop().unwrap_or(value),
            _ => value,
        }
    }

    /// Ends the innermost call and gives its value to the caller.
    #[inline]
    pub fn pop(&mut self, value: Value) {
        if let Some(frame) = self.end() {
            let value = if frame.constructs {
                self.instances.pop().unwrap_or(value)
            } else {
                value
            };
            put(&mut self.registers[frame.target as usize], value);
        }
    }

    /// Ends the innermost call with the value of one of its registers, or with `None`.
    #[allow(clippy::inline_always)] // Part of every call. Outlined, it makes calls 30 % slower.
    #[inline(always)]
    pub fn give(&mut self, src: Option<usize>) {
        let Some(&frame) = self.frames.last() else {
            return;
        };
        let target = frame.target as usize;
        let src = src.map(|src| frame.base as usize + src);
        if frame.constructs {
            self.pop(Value::None);
            return;
        }
        // Simple results go straight to their place instead of through memory.
        match src.map(|src| &mut self.registers[src]) {
            None => {
                self.end();
                place!(&mut self.registers[target], Value::None);
            }
            Some(&mut Value::Int(value)) => {
                self.end();
                put_int(&mut self.registers[target], value);
            }
            Some(value) => {
                let value = std::mem::take(value);
                self.pop(value);
            }
        }
    }

    /// Removes the innermost call.
    #[allow(clippy::inline_always)] // Part of every call. Outlined, it makes calls 30 % slower.
    #[inline(always)]
    fn end(&mut self) -> Option<Frame> {
        let frame = self.frames.pop()?;
        let function = self.functions.pop()?;
        let base = frame.base as usize;
        // Frames share registers, so a finished one must not keep values alive.
        for slot in &mut self.registers[base..base + function.code.registers] {
            if !slot.is_plain() {
                release(slot);
            }
        }
        Some(frame)
    }

    /// Returns the places of the active calls, innermost first.
    fn locations(&self) -> impl Iterator<Item = Location> + '_ {
        let calls = self.frames.iter().zip(&self.functions).rev();
        calls.map(|(frame, function)| location(frame, function))
    }

    /// The exception that the innermost `except` block handles.
    fn handled(&self) -> Value {
        for (frame, function) in self.frames.iter().zip(&self.functions).rev() {
            let chunk = &function.code.linked.chunk;
            // Inner blocks end first, so they come first.
            let block = chunk.handled.iter().find(|block| block.covers(frame.ip));
            if let Some(block) = block {
                return self.registers[frame.base as usize + usize::from(block.register)].clone();
            }
        }
        Value::None
    }

    /// Function, file, and line of the innermost call outside modules such as `logging`.
    fn caller(&self) -> Value {
        let Some(place) = self.locations().find(|place| !place.is_generated()) else {
            return Value::tuple(vec![Value::str("?"), Value::str("?"), Value::Int(0)]);
        };
        let line = line_of(&place.source.source, place.span);
        let line = i64::try_from(line).unwrap_or_default();
        let name = Value::str(&*place.source.name);
        Value::tuple(vec![Value::str(place.function), name, Value::Int(line)])
    }

    /// Drops the calls above a depth.
    fn truncate(&mut self, depth: usize) {
        let removed = self.frames.drain(depth..);
        self.functions.truncate(depth);
        let constructing = removed.filter(|frame| frame.constructs).count();
        let kept = self.instances.len() - constructing;
        self.instances.truncate(kept);
    }

    fn reset(&mut self) {
        self.frames.clear();
        self.functions.clear();
        self.instances.clear();
        self.handlers.clear();
        self.registers.fill_with(Value::default);
        self.can_park = false;
    }
}

/// Writes a register. Numbers need no cleanup, so replacing one skips the drop code.
///
/// The old value goes first. The new one is then written straight from processor registers
/// instead of being assembled in memory, which is several times faster.
#[allow(clippy::inline_always)] // Outlined, the value would travel through memory.
#[inline(always)]
pub fn put(slot: &mut Value, value: Value) {
    place!(slot, value);
}

/// Writes an integer into a register.
#[allow(clippy::inline_always)] // Outlined, the value would travel through memory.
#[inline(always)]
pub fn put_int(slot: &mut Value, value: i64) {
    /// Replaces a value of another type.
    #[inline(never)]
    fn replace(slot: &mut Value, value: i64) {
        *slot = Value::Int(value);
    }
    if let Value::Int(old) = slot {
        *old = value;
    } else {
        replace(slot, value);
    }
}

/// Drops the value of a register.
#[inline(never)]
pub fn release(slot: &mut Value) {
    *slot = Value::Undef;
}

fn location(frame: &Frame, function: &Function) -> Location {
    let code = &function.code;
    let chunk = &code.linked.chunk;
    Location {
        function: code.name().to_string(),
        source: Arc::clone(&chunk.source),
        span: chunk
            .spans
            .get(frame.ip.saturating_sub(1) as usize)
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

pub fn take_range(regs: &mut [Value], start: u16, count: usize) -> Vec<Value> {
    let start = usize::from(start);
    regs[start..start + count]
        .iter_mut()
        .map(std::mem::take)
        .collect()
}

pub fn make_set(items: Vec<Value>) -> Result {
    let mut set = Dict::with_capacity(items.len());
    for item in items {
        set.insert(item, Value::None)?;
    }
    Ok(Value::set(set))
}

pub fn make_dict(items: Vec<Value>) -> Result {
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

/// Last parameter of a native that takes any keyword: the unknown keywords arrive in a dict there.
const KEYWORDS: &str = "**";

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
        _ => matches_generic(value, ty),
    }
}

/// Checks every element of a collection, and every member of a union.
#[inline(never)]
fn matches_generic(value: &Value, ty: &Type) -> bool {
    match (ty, value) {
        (Type::Union(members), _) => members.iter().any(|member| matches_type(value, member)),
        (Type::ListOf(item), Value::List(items)) => {
            items.borrow().iter().all(|value| matches_type(value, item))
        }
        (Type::SetOf(item), Value::Set(items)) => {
            let items = items.borrow();
            items.iter().all(|(value, _)| matches_type(value, item))
        }
        (Type::DictOf(pair), Value::Dict(items)) => items
            .borrow()
            .iter()
            .all(|(key, value)| matches_type(key, &pair.0) && matches_type(value, &pair.1)),
        (Type::TupleAll(item), Value::Tuple(items)) => {
            items.iter().all(|value| matches_type(value, item))
        }
        (Type::TupleOf(types), Value::Tuple(items)) => {
            types.len() == items.len()
                && types
                    .iter()
                    .zip(items.iter())
                    .all(|(ty, value)| matches_type(value, ty))
        }
        (Type::Bytes, Value::Bytes(_)) => true,
        (Type::Moment(kind), Value::Moment(moment)) => moment.kind() == *kind,
        // The type came through another module of the program.
        (Type::Class(name), Value::Moment(moment)) => moment.kind().name() == name,
        (Type::Class(name), Value::Host(object)) => object.kind().name() == name,
        _ => false,
    }
}

/// Finds the first part of a collection that breaks its type, and describes it.
///
/// `path` collects the indexes that lead to it, such as `["items"][2]`.
fn describe_mismatch(value: &Value, ty: &Type, path: &mut String) -> String {
    let found = || format!("`{}`", value.type_name());
    // Follow the member of a union that has the right shape.
    let shaped = ty.members().iter().find(|ty| match ty {
        Type::ListOf(_) => matches!(value, Value::List(_)),
        Type::SetOf(_) => matches!(value, Value::Set(_)),
        Type::DictOf(_) => matches!(value, Value::Dict(_)),
        Type::TupleOf(_) | Type::TupleAll(_) => matches!(value, Value::Tuple(_)),
        _ => false,
    });
    let Some(ty) = shaped else {
        return found();
    };
    let mut inside = |index: String, value: &Value, ty: &Type| {
        path.push_str(&index);
        describe_mismatch(value, ty, path)
    };
    match (ty, value) {
        (Type::ListOf(item), Value::List(items)) => {
            let items = items.borrow();
            let wrong = items
                .iter()
                .enumerate()
                .find(|(_, value)| !matches_type(value, item));
            wrong.map_or_else(found, |(index, value)| {
                inside(format!("[{index}]"), value, item)
            })
        }
        (Type::TupleAll(item), Value::Tuple(items)) => {
            let wrong = items
                .iter()
                .enumerate()
                .find(|(_, value)| !matches_type(value, item));
            wrong.map_or_else(found, |(index, value)| {
                inside(format!("[{index}]"), value, item)
            })
        }
        (Type::TupleOf(types), Value::Tuple(items)) => {
            if types.len() != items.len() {
                return format!("a tuple of length {}", items.len());
            }
            let mut pairs = types.iter().zip(items.iter()).enumerate();
            let wrong = pairs.find(|(_, (ty, value))| !matches_type(value, ty));
            wrong.map_or_else(found, |(index, (ty, value))| {
                inside(format!("[{index}]"), value, ty)
            })
        }
        (Type::SetOf(item), Value::Set(items)) => {
            let items = items.borrow();
            let wrong = items.iter().find(|(value, _)| !matches_type(value, item));
            wrong.map_or_else(found, |(value, _)| {
                format!("an element of type `{}`", value.type_name())
            })
        }
        (Type::DictOf(pair), Value::Dict(items)) => {
            for (key, value) in items.borrow().iter() {
                let shown = match key {
                    Value::Str(key) => format!("{:?}", &***key),
                    Value::Int(key) => key.to_string(),
                    key => key.type_name(),
                };
                if !matches_type(key, &pair.0) {
                    return format!("the key {shown} of type `{}`", key.type_name());
                }
                if !matches_type(value, &pair.1) {
                    return inside(format!("[{shown}]"), value, &pair.1);
                }
            }
            found()
        }
        _ => found(),
    }
}

pub fn check_params(code: &Code, args: &[Value]) -> Result<()> {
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

pub fn wrong_type(expected: &Type, value: &Value) -> Box<Raise> {
    let mut path = String::new();
    let found = describe_mismatch(value, expected, &mut path);
    let place = if path.is_empty() {
        String::new()
    } else {
        format!(" at `{path}`")
    };
    raise_code(
        "TypeError",
        ErrorCode::RuntimeAnnotMismatch,
        format!("expected `{expected}`, found {found}{place}"),
    )
}

/// Error about a value that does not fit a declared field.
pub fn wrong_field(class: &Class, name: Sym, expected: &Type, value: &Value) -> Box<Raise> {
    let mut path = String::new();
    let found = describe_mismatch(value, expected, &mut path);
    let name = name.as_str();
    let place = if path.is_empty() {
        String::new()
    } else {
        format!(" at `{name}{path}`")
    };
    raise_code(
        "TypeError",
        ErrorCode::RuntimeAnnotMismatch,
        format!(
            "field `{name}` of `{}` expects `{expected}`, found {found}{place}",
            class.name
        ),
    )
}

pub fn undefined(name: &str) -> Box<Raise> {
    raise("NameError", format!("undefined name `{name}`"))
}

/// A captured variable was read before it was set. The source text holds its name.
pub fn unset_cell(code: &Code, ip: usize) -> Box<Raise> {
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
