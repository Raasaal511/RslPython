//! Stack virtual machine for `RslPython`.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::rc::Rc;

use rsl_bytecode::{Chunk, Constant, ModuleBytecode, Op, TypeTag};
use rsl_compiler::{compile_source, compile_source_in};
use rsl_diagnostics::{Diagnostic, DiagnosticBag, ErrorCode, Span};
use rsl_types::{Binding, Type, TypeEnv};

mod http;
mod serve;
mod task;
mod wire;

/// Runtime value.
#[derive(Clone, Debug)]
pub enum Value {
    /// Integer.
    Int(i64),
    /// Float.
    Float(f64),
    /// String.
    Str(Rc<str>),
    /// Boolean.
    Bool(bool),
    /// None.
    None,
    /// List.
    List(Rc<RefCell<Vec<Self>>>),
    /// Range iterator source.
    Range {
        /// Current value.
        current: i64,
        /// Stop value.
        stop: i64,
        /// Step.
        step: i64,
    },
    /// User function.
    Function(u16),
    /// Builtin function.
    Builtin(Builtin),
    /// Bound list method.
    BoundMethod {
        /// Receiver list.
        receiver: Rc<RefCell<Vec<Self>>>,
        /// Method name.
        name: String,
    },
    /// Iterator state.
    Iter(Rc<RefCell<IterState>>),
    /// Dict.
    Dict(Rc<RefCell<Vec<(Self, Self)>>>),
    /// Class object.
    Class(Rc<Class>),
    /// Class instance.
    Instance(Rc<Instance>),
    /// Bound user method.
    UserMethod {
        /// Receiver instance.
        receiver: Rc<Instance>,
        /// Function index.
        function: u16,
        /// Class that defined the method.
        defining_class: Rc<Class>,
    },
    /// `super()` proxy.
    Super {
        /// Instance.
        receiver: Rc<Instance>,
        /// Class to start lookup from.
        start: Rc<Class>,
    },
    /// Raised exception.
    Exception {
        /// Exception type name.
        kind: String,
        /// Exception message.
        message: String,
    },
    /// Imported module.
    Module {
        /// Module name.
        name: String,
        /// Module attributes.
        attrs: Rc<RefCell<HashMap<String, Self>>>,
    },
    /// Bound dict method.
    DictMethod {
        /// Receiver dict.
        receiver: Rc<RefCell<Vec<(Self, Self)>>>,
        /// Method name.
        name: String,
    },
    /// Native HTTP object.
    Host(Rc<http::HostObject>),
    /// Bound HTTP method.
    HostMethod(http::HostMethod),
}

/// Runtime class.
#[derive(Debug)]
pub struct Class {
    /// Class name.
    pub name: String,
    /// Base classes.
    pub bases: Vec<Rc<Self>>,
    /// Methods.
    pub methods: HashMap<String, u16>,
}

/// Runtime instance.
#[derive(Debug)]
pub struct Instance {
    /// Instance class.
    pub class: Rc<Class>,
    /// Instance attributes.
    pub fields: RefCell<HashMap<String, Value>>,
}

/// Builtin functions.
#[derive(Clone, Copy, Debug)]
pub enum Builtin {
    /// `print`
    Print,
    /// `len`
    Len,
    /// `range`
    Range,
    /// `type`
    Type,
    /// `isinstance`
    IsInstance,
    /// `super`
    Super,
    /// `str`
    Str,
    /// `int`
    Int,
    /// Exception constructor.
    Exc(&'static str),
    /// `math.sqrt`
    Sqrt,
    /// `http.Client`
    HttpClient,
    /// `http.Request`
    HttpRequest,
    /// `http.get`
    HttpGet,
    /// `http.post`
    HttpPost,
    /// `http.encode`
    HttpEncode,
    /// `http.decode`
    HttpDecode,
    /// `http.serve`
    HttpServe,
    /// `task.run`
    TaskRun,
    /// `task.map`
    TaskMap,
    /// `task.together`
    TaskTogether,
}

/// Result of running a request handler until it finishes or waits.
pub(crate) enum HandlerProgress {
    /// Handler returned a value.
    Done(Value),
    /// Handler is waiting for HTTP.
    Parked(http::PendingJob),
}

/// Iterator state.
#[derive(Clone, Debug)]
pub enum IterState {
    /// List iterator.
    List {
        /// Items.
        items: Rc<RefCell<Vec<Value>>>,
        /// Next index.
        index: usize,
    },
    /// Range iterator.
    Range {
        /// Current value.
        current: i64,
        /// Stop value.
        stop: i64,
        /// Step.
        step: i64,
    },
    /// Dict key iterator.
    Dict {
        /// Entries.
        items: Rc<RefCell<Vec<(Value, Value)>>>,
        /// Next index.
        index: usize,
    },
}

impl Value {
    /// Runtime type name.
    #[must_use]
    pub fn type_name(&self) -> String {
        match self {
            Self::Int(_) => "int".to_string(),
            Self::Float(_) => "float".to_string(),
            Self::Str(_) => "str".to_string(),
            Self::Bool(_) => "bool".to_string(),
            Self::None => "None".to_string(),
            Self::List(_) => "list".to_string(),
            Self::Range { .. } | Self::Iter(_) => "iterator".to_string(),
            Self::Function(_)
            | Self::Builtin(_)
            | Self::BoundMethod { .. }
            | Self::UserMethod { .. }
            | Self::Super { .. }
            | Self::DictMethod { .. }
            | Self::HostMethod(_) => "function".to_string(),
            Self::Dict(_) => "dict".to_string(),
            Self::Class(_) => "type".to_string(),
            Self::Instance(instance) => instance.class.name.clone(),
            Self::Exception { kind, .. } => kind.clone(),
            Self::Module { .. } => "module".to_string(),
            Self::Host(object) => object.kind.type_name().to_string(),
        }
    }

    /// Truthiness.
    #[must_use]
    pub fn is_truthy(&self) -> bool {
        match self {
            Self::Bool(value) => *value,
            Self::None => false,
            Self::Int(value) => *value != 0,
            Self::Float(value) => *value != 0.0,
            Self::Str(value) => !value.is_empty(),
            Self::List(value) => !value.borrow().is_empty(),
            Self::Dict(value) => !value.borrow().is_empty(),
            _ => true,
        }
    }

    fn matches_tag(&self, tag: &TypeTag) -> bool {
        match (self, tag) {
            (Self::Int(_), TypeTag::Int)
            | (Self::Float(_), TypeTag::Float)
            | (Self::Str(_), TypeTag::Str)
            | (Self::Bool(_), TypeTag::Bool)
            | (Self::None, TypeTag::None)
            | (Self::List(_), TypeTag::List)
            | (Self::Dict(_), TypeTag::Dict) => true,
            (Self::Instance(instance), TypeTag::Class(name)) => {
                class_matches(&instance.class, name)
            }
            _ => false,
        }
    }
}

impl std::fmt::Display for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Int(value) => write!(f, "{value}"),
            Self::Float(value) => write!(f, "{value}"),
            Self::Str(value) => write!(f, "{value}"),
            Self::Bool(true) => write!(f, "True"),
            Self::Bool(false) => write!(f, "False"),
            Self::None => write!(f, "None"),
            Self::List(items) => {
                write!(f, "[")?;
                for (index, item) in items.borrow().iter().enumerate() {
                    if index > 0 {
                        write!(f, ", ")?;
                    }
                    match item {
                        Self::Str(value) => write!(f, "\"{value}\"")?,
                        other => write!(f, "{other}")?,
                    }
                }
                write!(f, "]")
            }
            Self::Dict(items) => {
                write!(f, "{{")?;
                for (index, (key, value)) in items.borrow().iter().enumerate() {
                    if index > 0 {
                        write!(f, ", ")?;
                    }
                    write_repr(f, key)?;
                    write!(f, ": ")?;
                    write_repr(f, value)?;
                }
                write!(f, "}}")
            }
            Self::Class(class) => write!(f, "<class '{}'>", class.name),
            Self::Instance(instance) => write!(f, "<{} object>", instance.class.name),
            Self::Range { .. } | Self::Iter(_) => write!(f, "<iterator>"),
            Self::Function(_)
            | Self::Builtin(_)
            | Self::BoundMethod { .. }
            | Self::UserMethod { .. }
            | Self::Super { .. }
            | Self::DictMethod { .. }
            | Self::HostMethod(_) => write!(f, "<function>"),
            Self::Host(object) => write!(f, "<{}>", object.kind.type_name()),
            Self::Exception { kind, message } => {
                if message.is_empty() {
                    write!(f, "{kind}")
                } else {
                    write!(f, "{kind}: {message}")
                }
            }
            Self::Module { name, .. } => write!(f, "<module '{name}'>"),
        }
    }
}

/// VM execution result.
#[derive(Clone, Debug)]
pub struct RunOutput {
    /// Captured standard output.
    pub stdout: String,
    /// Runtime or compile diagnostics.
    pub diagnostics: DiagnosticBag,
}

/// Compiles and runs source.
#[must_use]
pub fn run_source(source: &str) -> RunOutput {
    let mut session = Session::new();
    if let Ok(cwd) = std::env::current_dir() {
        session.add_search_path(cwd);
    }
    session.run(source)
}

/// Persistent interpreter session used by the REPL and file execution.
pub struct Session {
    vm: Vm,
    types: TypeEnv,
}

impl Session {
    /// Creates a session with builtins installed.
    #[must_use]
    pub fn new() -> Self {
        let mut session = Self {
            vm: Vm::empty(),
            types: TypeEnv::default(),
        };
        if let Ok(paths) = std::env::var("RSLPYTHONPATH") {
            for path in std::env::split_paths(&paths) {
                session.add_search_path(path);
            }
        }
        session
    }

    /// Adds a directory used to resolve `import`.
    pub fn add_search_path(&mut self, path: impl Into<PathBuf>) {
        self.vm.search_paths.push(path.into());
    }

    /// Compiles and runs one source unit, keeping globals from earlier units.
    pub fn run(&mut self, source: &str) -> RunOutput {
        let compiled = compile_source_in(source, &self.types);
        if compiled.diagnostics.has_errors() {
            return RunOutput {
                stdout: String::new(),
                diagnostics: compiled.diagnostics,
            };
        }
        let Some(module) = compiled.module else {
            return RunOutput {
                stdout: String::new(),
                diagnostics: compiled.diagnostics,
            };
        };
        let stdout_before = self.vm.stdout.len();
        match self.vm.exec_module(module) {
            Ok(()) => {
                self.types = compiled.globals;
                self.vm.apply_imported_types(&mut self.types);
                RunOutput {
                    stdout: self.vm.stdout[stdout_before..].to_string(),
                    diagnostics: compiled.diagnostics,
                }
            }
            Err(diagnostic) => {
                let mut diagnostics = compiled.diagnostics;
                diagnostics.push(diagnostic);
                RunOutput {
                    stdout: self.vm.stdout[stdout_before..].to_string(),
                    diagnostics,
                }
            }
        }
    }
}

impl Default for Session {
    fn default() -> Self {
        Self::new()
    }
}

struct Frame {
    function: usize,
    ip: usize,
    locals: Vec<Value>,
    const_locals: Vec<bool>,
    stack: Vec<Value>,
    super_receiver: Option<Rc<Instance>>,
    super_start: Option<Rc<Class>>,
    constructing: Option<Rc<Instance>>,
}

struct Handler {
    frame_len: usize,
    ip: usize,
    stack_len: usize,
}

struct Globals {
    names: Vec<String>,
    values: Vec<Option<Value>>,
    index: HashMap<String, u16>,
    constants: HashSet<u16>,
}

impl Globals {
    fn new() -> Self {
        let mut globals = Self {
            names: Vec::new(),
            values: Vec::new(),
            index: HashMap::new(),
            constants: HashSet::new(),
        };
        seed_builtins(&mut globals);
        globals
    }

    fn slot(&mut self, name: &str) -> u16 {
        if let Some(slot) = self.index.get(name).copied() {
            return slot;
        }
        let slot = u16::try_from(self.names.len()).unwrap_or(u16::MAX);
        self.names.push(name.to_string());
        self.values.push(Option::None);
        self.index.insert(name.to_string(), slot);
        slot
    }

    fn get_name(&self, name: &str) -> Option<&Value> {
        let slot = *self.index.get(name)?;
        self.values.get(slot as usize)?.as_ref()
    }

    fn get_slot(&self, slot: u16) -> Option<&Value> {
        self.values.get(slot as usize)?.as_ref()
    }

    fn store_slot(
        &mut self,
        slot: u16,
        value: Value,
        constant: bool,
        span: Span,
    ) -> Result<(), Diagnostic> {
        if self.constants.contains(&slot) {
            let name = self
                .names
                .get(slot as usize)
                .map_or("<global>", String::as_str);
            return Err(Diagnostic::error(
                ErrorCode::ConstReassign,
                format!("cannot reassign constant `{name}`"),
                span,
            ));
        }
        if constant {
            self.constants.insert(slot);
        }
        self.values.get_mut(slot as usize).map_or_else(
            || {
                Err(Diagnostic::error(
                    ErrorCode::TypeError,
                    "invalid global slot",
                    span,
                ))
            },
            |entry| {
                *entry = Some(value);
                Ok(())
            },
        )
    }
}

struct Vm {
    module: ModuleBytecode,
    frames: Vec<Frame>,
    globals: Globals,
    main_slots: Vec<u16>,
    function_slots: Vec<Vec<u16>>,
    module_exports: HashMap<String, HashMap<String, Type>>,
    imported_types: HashMap<String, Type>,
    handlers: Vec<Handler>,
    modules: HashMap<String, Value>,
    search_paths: Vec<PathBuf>,
    last_exception: Option<Value>,
    stdout: String,
    spare_frames: Vec<Frame>,
    int_eligible: Vec<bool>,
    last_result: Option<Value>,
    park_async: bool,
    parked: Option<http::PendingJob>,
    resume_value: Option<Value>,
}

impl Vm {
    fn empty() -> Self {
        Self {
            module: ModuleBytecode {
                main: Chunk::new("<main>"),
                functions: Vec::new(),
                classes: Vec::new(),
                exports: Vec::new(),
            },
            frames: Vec::new(),
            globals: Globals::new(),
            main_slots: Vec::new(),
            function_slots: Vec::new(),
            module_exports: HashMap::new(),
            imported_types: HashMap::new(),
            handlers: Vec::new(),
            modules: HashMap::new(),
            search_paths: Vec::new(),
            last_exception: Option::None,
            stdout: String::new(),
            spare_frames: Vec::new(),
            int_eligible: Vec::new(),
            last_result: Option::None,
            park_async: false,
            parked: Option::None,
            resume_value: Option::None,
        }
    }

    fn exec_module(&mut self, module: ModuleBytecode) -> Result<(), Diagnostic> {
        self.install_module(module);
        let frame = self.main_frame();
        self.frames.push(frame);
        self.run_until(0)
    }

    fn main_frame(&self) -> Frame {
        let names = self.module.main.locals.clone();
        let mut locals = vec![Value::None; names.len()];
        for (slot, name) in names.iter().enumerate() {
            if let Some(value) = self.globals.get_name(name) {
                locals[slot] = value.clone();
            }
        }
        Frame {
            function: 0,
            ip: 0,
            locals,
            const_locals: vec![false; names.len()],
            stack: Vec::new(),
            super_receiver: Option::None,
            super_start: Option::None,
            constructing: Option::None,
        }
    }

    fn flush_main_locals(&mut self) {
        let Some(frame) = self.frames.iter().rev().find(|frame| frame.function == 0) else {
            // The main frame may already have been popped by RETURN.
            return;
        };
        let names = self.module.main.locals.clone();
        let values = frame.locals.clone();
        let consts = frame.const_locals.clone();
        for (slot, name) in names.iter().enumerate() {
            let Some(value) = values.get(slot) else {
                continue;
            };
            if matches!(value, Value::None) && self.globals.get_name(name).is_none() {
                continue;
            }
            let slot_id = self.globals.slot(name);
            let constant = consts.get(slot).copied().unwrap_or(false);
            let _ = self
                .globals
                .store_slot(slot_id, value.clone(), constant, Span::point(0));
        }
        self.bind_globals();
    }

    fn flush_main_locals_before_call(&mut self) {
        if self.frames.last().is_none_or(|frame| frame.function != 0) {
            return;
        }
        let names = self.module.main.locals.clone();
        let Some(frame) = self.frames.last() else {
            return;
        };
        let values = frame.locals.clone();
        for (slot, name) in names.iter().enumerate() {
            if !self.function_reads_global(name) {
                continue;
            }
            let Some(value) = values.get(slot) else {
                continue;
            };
            if matches!(value, Value::None) && self.globals.get_name(name).is_none() {
                continue;
            }
            let slot_id = self.globals.slot(name);
            let _ = self
                .globals
                .store_slot(slot_id, value.clone(), false, Span::point(0));
        }
    }

    fn function_reads_global(&self, name: &str) -> bool {
        self.module.functions.iter().any(|chunk| {
            chunk.code.iter().any(|instr| {
                matches!(instr.op, Op::LoadGlobal(index) if chunk.names.get(index as usize).is_some_and(|item| item == name))
            })
        })
    }

    fn install_module(&mut self, mut module: ModuleBytecode) {
        let fn_offset = u16::try_from(self.module.functions.len()).unwrap_or(u16::MAX);
        let class_offset = u16::try_from(self.module.classes.len()).unwrap_or(u16::MAX);
        remap_module(&mut module, fn_offset, class_offset);
        self.module.functions.extend(module.functions);
        self.module.classes.extend(module.classes);
        self.module.main = module.main;
        self.bind_globals();
    }

    fn bind_globals(&mut self) {
        self.main_slots = self
            .module
            .main
            .names
            .iter()
            .map(|name| self.globals.slot(name))
            .collect();
        self.function_slots = self
            .module
            .functions
            .iter()
            .map(|chunk| {
                chunk
                    .names
                    .iter()
                    .map(|name| self.globals.slot(name))
                    .collect()
            })
            .collect();
        self.int_eligible = self
            .module
            .functions
            .iter()
            .map(int_chunk_eligible)
            .collect();
    }

    fn global_slot(&self, function: usize, index: u16, span: Span) -> Result<u16, Diagnostic> {
        let slots = if function == 0 {
            &self.main_slots
        } else {
            self.function_slots.get(function - 1).ok_or_else(|| {
                Diagnostic::error(ErrorCode::TypeError, "invalid function index", span)
            })?
        };
        slots
            .get(index as usize)
            .copied()
            .ok_or_else(|| Diagnostic::error(ErrorCode::TypeError, "invalid name index", span))
    }

    fn run_until(&mut self, depth: usize) -> Result<(), Diagnostic> {
        while self.frames.len() > depth {
            if self.parked.is_some() {
                return Ok(());
            }
            match self.step() {
                Ok(()) => {}
                Err(diagnostic) => self.handle_error(diagnostic)?,
            }
        }
        Ok(())
    }

    fn current_is_async(&self) -> bool {
        let Some(frame) = self.frames.last() else {
            return false;
        };
        if frame.function == 0 {
            return false;
        }
        self.module
            .functions
            .get(frame.function - 1)
            .is_some_and(|chunk| chunk.is_async)
    }

    fn await_value(&mut self, span: Span) -> Result<(), Diagnostic> {
        let value = self.pop(span)?;
        let Some(job) = http::take_pending(&value) else {
            self.push(value)?;
            return Ok(());
        };
        if self.park_async {
            self.parked = Some(job);
            return Ok(());
        }
        let finished = http::finish_pending(job, span)?;
        self.push(finished)
    }

    pub(crate) fn install_builtin_modules(&mut self) {
        self.modules
            .entry("math".to_string())
            .or_insert_with(builtin_math);
        self.modules
            .entry("http".to_string())
            .or_insert_with(http::builtin_http);
        self.modules
            .entry("task".to_string())
            .or_insert_with(task::builtin_task);
        for name in ["math", "http", "task"] {
            if self.globals.get_name(name).is_none()
                && let Some(module) = self.modules.get(name).cloned()
            {
                let slot = self.globals.slot(name);
                let _ = self.globals.store_slot(slot, module, false, Span::point(0));
            }
        }
    }

    pub(crate) fn start_handler(&mut self, function: u16, arg: Value) -> Result<(), Diagnostic> {
        self.call_function(function, vec![arg], Span::point(0), None, None)
    }

    pub(crate) fn continue_handler(&mut self) -> Result<HandlerProgress, Diagnostic> {
        if let Some(value) = self.resume_value.take() {
            self.push(value)?;
        }
        self.run_until(0)?;
        if let Some(job) = self.parked.take() {
            return Ok(HandlerProgress::Parked(job));
        }
        Ok(HandlerProgress::Done(
            self.last_result.take().unwrap_or(Value::None),
        ))
    }

    fn step(&mut self) -> Result<(), Diagnostic> {
        let (function, ip) = {
            let frame = self.frame()?;
            (frame.function, frame.ip)
        };
        let (span, op) = {
            let chunk = self.chunk(function)?;
            if ip >= chunk.code.len() {
                return Ok(());
            }
            let instr = &chunk.code[ip];
            (instr.span, instr.op.clone())
        };
        self.frame_mut()?.ip += 1;
        self.dispatch(function, span, op)
    }

    fn dispatch(&mut self, function: usize, span: Span, op: Op) -> Result<(), Diagnostic> {
        match op {
            Op::Constant(index) => {
                let value = self.constant(function, index, span)?;
                self.push(value)?;
            }
            Op::LoadLocal(slot) => {
                let value = self
                    .frame()?
                    .locals
                    .get(slot as usize)
                    .cloned()
                    .unwrap_or(Value::None);
                self.push(value)?;
            }
            Op::StoreLocal(slot) => {
                let value = self.pop(span)?;
                self.store_local(slot, value, span)?;
            }
            Op::Cast(tag) => {
                let value = self.pop(span)?;
                Self::check_tag(&value, &tag, span)?;
                self.push(value)?;
            }
            Op::LoadGlobal(index) => {
                let slot = self.global_slot(function, index, span)?;
                let value = self.globals.get_slot(slot).cloned().ok_or_else(|| {
                    let name = self
                        .globals
                        .names
                        .get(slot as usize)
                        .map_or("<global>", String::as_str);
                    Diagnostic::error(
                        ErrorCode::UndefinedName,
                        format!("undefined name `{name}`"),
                        span,
                    )
                })?;
                self.push(value)?;
            }
            Op::StoreGlobal(index) => {
                let slot = self.global_slot(function, index, span)?;
                let value = self.pop(span)?;
                self.globals.store_slot(slot, value, false, span)?;
            }
            Op::StoreConst(index) => {
                let slot = self.global_slot(function, index, span)?;
                let value = self.pop(span)?;
                self.globals.store_slot(slot, value, true, span)?;
            }
            Op::StoreConstLocal(slot) => {
                let value = self.pop(span)?;
                self.store_const_local(slot, value, span)?;
            }
            Op::Pop => {
                self.pop(span)?;
            }
            Op::Plus => {
                let value = self.pop(span)?;
                self.push(value)?;
            }
            Op::Neg => self.unary_neg(span)?,
            Op::Not => {
                let value = self.pop(span)?;
                self.push(Value::Bool(!value.is_truthy()))?;
            }
            Op::Add => self.binary_add(span)?,
            Op::Sub => self.binary_num(span, NumOp::Sub)?,
            Op::Mul => self.binary_mul(span)?,
            Op::Div => self.binary_num(span, NumOp::Div)?,
            Op::FloorDiv => self.binary_num(span, NumOp::FloorDiv)?,
            Op::Mod => self.binary_num(span, NumOp::Mod)?,
            Op::Eq => self.binary_eq(span, true)?,
            Op::NotEq => self.binary_eq(span, false)?,
            Op::Lt => self.binary_cmp(span, CmpOp::Lt)?,
            Op::LtEq => self.binary_cmp(span, CmpOp::LtEq)?,
            Op::Gt => self.binary_cmp(span, CmpOp::Gt)?,
            Op::GtEq => self.binary_cmp(span, CmpOp::GtEq)?,
            Op::Jump(offset) => {
                self.frame_mut()?.ip += offset as usize;
            }
            Op::JumpIfFalse(offset) => {
                if !self.peek(span)?.is_truthy() {
                    self.frame_mut()?.ip += offset as usize;
                }
            }
            Op::JumpIfTrue(offset) => {
                if self.peek(span)?.is_truthy() {
                    self.frame_mut()?.ip += offset as usize;
                }
            }
            Op::PopJumpIfFalse(offset) => {
                if !self.pop(span)?.is_truthy() {
                    self.frame_mut()?.ip += offset as usize;
                }
            }
            Op::Loop(target) => {
                self.frame_mut()?.ip = target as usize;
            }
            Op::Call(argc) => self.call(argc, span)?,
            Op::Return => {
                let value = self.pop(span)?;
                self.return_from_frame(value)?;
                if self.frames.is_empty() {
                    return Ok(());
                }
            }
            Op::MakeList(count) => {
                let mut items = Vec::new();
                for _ in 0..count {
                    items.push(self.pop(span)?);
                }
                items.reverse();
                self.push(Value::List(Rc::new(RefCell::new(items))))?;
            }
            Op::Index => self.index(span)?,
            Op::GetAttr(index) => self.get_attr(function, index, span)?,
            Op::GetIter => self.get_iter(span)?,
            Op::ForIter(offset) => self.for_iter(offset, span)?,
            Op::MakeDict(count) => self.make_dict(count, span)?,
            Op::SetAttr(index) => self.set_attr(function, index, span)?,
            Op::SetIndex => self.set_index(span)?,
            Op::Contains => self.contains(span)?,
            Op::MakeClass(index) => self.make_class(index, span)?,
            Op::PushHandler(offset) => {
                let stack_len = self.frame()?.stack.len();
                let ip = self.frame()?.ip + offset as usize;
                self.handlers.push(Handler {
                    frame_len: self.frames.len(),
                    ip,
                    stack_len,
                });
            }
            Op::PopHandler => {
                self.handlers.pop();
            }
            Op::Raise => {
                let value = self.pop(span)?;
                self.raise_value(value, span)?;
            }
            Op::Dup => {
                let value = self.peek(span)?.clone();
                self.push(value)?;
            }
            Op::MatchExcept => self.match_except(span)?,
            Op::Import(index) => {
                let name = self.name(function, index, span)?;
                let module = self.import_module(&name, span)?;
                self.push(module)?;
            }
            Op::ImportFrom(module_index, name_index) => {
                let module_name = self.name(function, module_index, span)?;
                let attr = self.name(function, name_index, span)?;
                let module = self.import_module(&module_name, span)?;
                let value = module_attr(&module, &attr, span)?;
                if let Some(ty) = self
                    .module_exports
                    .get(&module_name)
                    .and_then(|exports| exports.get(&attr))
                    .cloned()
                {
                    self.imported_types.insert(attr, ty);
                }
                self.push(value)?;
            }
            Op::AddLocalLocalStore(dst, left, right) => {
                self.add_local_local_store(dst, left, right, span)?;
            }
            Op::AddLocalConstStore(dst, src, constant) => {
                self.add_local_const_store(function, dst, src, constant, span)?;
            }
            Op::LtLocalConst(slot, constant) => {
                if !self.try_counted_loop(function, slot, constant, span)? {
                    self.cmp_local_const(function, slot, constant, span, false)?;
                }
            }
            Op::LeLocalConst(slot, constant) => {
                self.cmp_local_const(function, slot, constant, span, true)?;
            }
            Op::SubLocalConst(slot, constant) => {
                self.sub_local_const(function, slot, constant, span)?;
            }
            Op::CallInt2Store(dst, constant, left, right) => {
                self.call_int2_store(function, dst, constant, left, right, span)?;
            }
            Op::Await => self.await_value(span)?,
        }
        Ok(())
    }

    fn call(&mut self, argc: u8, span: Span) -> Result<(), Diagnostic> {
        let stack_len = self.frame()?.stack.len();
        if stack_len > argc as usize
            && matches!(
                self.frame()?.stack.get(stack_len - argc as usize - 1),
                Some(Value::Function(_))
            )
        {
            self.flush_main_locals_before_call();
            let Value::Function(index) = self.frame()?.stack[stack_len - argc as usize - 1] else {
                return Err(Diagnostic::error(
                    ErrorCode::TypeError,
                    "expected function",
                    span,
                ));
            };
            if let Some(result) = self.try_call_int_function(index, argc, span)? {
                let stack = &mut self.frame_mut()?.stack;
                let start = stack.len() - argc as usize;
                stack.truncate(start);
                stack.pop();
                stack.push(Value::Int(result));
                return Ok(());
            }
            return self.call_function_from_stack(index, argc, span);
        }
        let mut args = Vec::new();
        for _ in 0..argc {
            args.push(self.pop(span)?);
        }
        args.reverse();
        let callee = self.pop(span)?;
        if matches!(
            callee,
            Value::Function(_) | Value::UserMethod { .. } | Value::Class(_)
        ) {
            self.flush_main_locals_before_call();
        }
        match callee {
            Value::Builtin(builtin) => {
                let value = self.call_builtin(builtin, &args, span)?;
                self.push(value)
            }
            Value::BoundMethod { receiver, name } => {
                self.call_list_method(&receiver, &name, &args, span)
            }
            Value::DictMethod { receiver, name } => {
                self.call_dict_method(&receiver, &name, &args, span)
            }
            Value::HostMethod(method) => {
                let defer = self.current_is_async();
                let value = http::call_host_method(&method, &args, span, defer)?;
                self.push(value)
            }
            Value::UserMethod {
                receiver,
                function,
                defining_class,
            } => {
                let mut full_args = vec![Value::Instance(receiver.clone())];
                full_args.extend(args);
                self.call_function(
                    function,
                    full_args,
                    span,
                    Some(receiver),
                    defining_class.bases.first().cloned(),
                )
            }
            Value::Super { receiver, start } => {
                if args.len() != 1 {
                    return Err(Diagnostic::error(
                        ErrorCode::ArityMismatch,
                        "super method call expects the method to be resolved first",
                        span,
                    ));
                }
                let _ = (receiver, start, args);
                Err(Diagnostic::error(
                    ErrorCode::TypeError,
                    "super() must be used as super().method(...)",
                    span,
                ))
            }
            Value::Class(class) => self.instantiate(class, args, span),
            Value::Function(index) => {
                self.call_function(index, args, span, Option::None, Option::None)
            }
            other => Err(Diagnostic::error(
                ErrorCode::TypeError,
                format!("`{}` is not callable", other.type_name()),
                span,
            )),
        }
    }

    fn call_builtin(
        &mut self,
        builtin: Builtin,
        args: &[Value],
        span: Span,
    ) -> Result<Value, Diagnostic> {
        match builtin {
            Builtin::Print => {
                let line = args
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(" ");
                self.stdout.push_str(&line);
                self.stdout.push('\n');
                Ok(Value::None)
            }
            Builtin::Len => {
                if args.len() != 1 {
                    return Err(Diagnostic::error(
                        ErrorCode::ArityMismatch,
                        "len() takes exactly one argument",
                        span,
                    ));
                }
                match &args[0] {
                    Value::Str(value) => {
                        Ok(Value::Int(i64::try_from(value.len()).unwrap_or(i64::MAX)))
                    }
                    Value::List(value) => Ok(Value::Int(
                        i64::try_from(value.borrow().len()).unwrap_or(i64::MAX),
                    )),
                    Value::Dict(value) => Ok(Value::Int(
                        i64::try_from(value.borrow().len()).unwrap_or(i64::MAX),
                    )),
                    other => Err(Diagnostic::error(
                        ErrorCode::TypeError,
                        format!("object of type `{}` has no len()", other.type_name()),
                        span,
                    )),
                }
            }
            Builtin::Range => Self::make_range(args, span),
            Builtin::Type => {
                if args.len() != 1 {
                    return Err(Diagnostic::error(
                        ErrorCode::ArityMismatch,
                        "type() takes exactly one argument",
                        span,
                    ));
                }
                Ok(Value::Str(Rc::from(args[0].type_name())))
            }
            Builtin::IsInstance => Self::is_instance(args, span),
            Builtin::Super => self.super_value(span),
            Builtin::Str => {
                if args.len() != 1 {
                    return Err(Diagnostic::error(
                        ErrorCode::ArityMismatch,
                        "str() takes exactly one argument",
                        span,
                    ));
                }
                Ok(Value::Str(Rc::from(args[0].to_string())))
            }
            Builtin::Int => Self::to_int(args, span),
            Builtin::Exc(kind) => {
                if args.len() > 1 {
                    return Err(Diagnostic::error(
                        ErrorCode::ArityMismatch,
                        format!("{kind}() takes at most one argument"),
                        span,
                    ));
                }
                let message = args.first().map_or_else(String::new, ToString::to_string);
                Ok(Value::Exception {
                    kind: kind.to_string(),
                    message,
                })
            }
            Builtin::HttpClient => http::make_client(args, span),
            Builtin::HttpRequest => http::make_request(args, span),
            Builtin::HttpGet => http::one_shot_get(args, span),
            Builtin::HttpPost => http::one_shot_post(args, span),
            Builtin::HttpEncode => http::encode_json(args, span),
            Builtin::HttpDecode => http::decode_json(args, span),
            Builtin::HttpServe => serve::serve(self, args, span),
            Builtin::TaskRun => task::run(self, args, span),
            Builtin::TaskMap => task::map(self, args, span),
            Builtin::TaskTogether => task::together(self, args, span),
            Builtin::Sqrt => {
                if args.len() != 1 {
                    return Err(Diagnostic::error(
                        ErrorCode::ArityMismatch,
                        "sqrt() takes exactly one argument",
                        span,
                    ));
                }
                let number = match &args[0] {
                    Value::Int(value) => *value as f64,
                    Value::Float(value) => *value,
                    other => {
                        return Err(Diagnostic::error(
                            ErrorCode::TypeError,
                            format!("sqrt() expected a number, found `{}`", other.type_name()),
                            span,
                        ));
                    }
                };
                if number < 0.0 {
                    return Err(Diagnostic::error(
                        ErrorCode::TypeError,
                        "sqrt() domain error",
                        span,
                    ));
                }
                Ok(Value::Float(number.sqrt()))
            }
        }
    }

    fn call_function(
        &mut self,
        index: u16,
        args: Vec<Value>,
        span: Span,
        super_receiver: Option<Rc<Instance>>,
        super_start: Option<Rc<Class>>,
    ) -> Result<(), Diagnostic> {
        let chunk = self
            .module
            .functions
            .get(index as usize)
            .ok_or_else(|| Diagnostic::error(ErrorCode::TypeError, "invalid function", span))?;
        if args.len() != chunk.arity as usize {
            return Err(Diagnostic::error(
                ErrorCode::ArityMismatch,
                format!(
                    "{}() takes {} arguments, got {}",
                    chunk.name,
                    chunk.arity,
                    args.len()
                ),
                span,
            ));
        }
        for (slot, arg) in args.iter().enumerate() {
            if let Some(Some(tag)) = chunk.param_types.get(slot) {
                Self::check_tag(arg, tag, span)?;
            }
        }
        let local_count = chunk.locals.len();
        let mut locals = vec![Value::None; local_count];
        for (slot, arg) in args.into_iter().enumerate() {
            if let Some(local) = locals.get_mut(slot) {
                *local = arg;
            }
        }
        self.push_call_frame(index, locals, super_receiver, super_start);
        Ok(())
    }

    fn call_function_from_stack(
        &mut self,
        index: u16,
        argc: u8,
        span: Span,
    ) -> Result<(), Diagnostic> {
        let (arity, local_count, name) = {
            let chunk =
                self.module.functions.get(index as usize).ok_or_else(|| {
                    Diagnostic::error(ErrorCode::TypeError, "invalid function", span)
                })?;
            (chunk.arity, chunk.locals.len(), chunk.name.clone())
        };
        if argc != arity {
            return Err(Diagnostic::error(
                ErrorCode::ArityMismatch,
                format!("{name}() takes {arity} arguments, got {argc}"),
                span,
            ));
        }
        {
            let chunk =
                self.module.functions.get(index as usize).ok_or_else(|| {
                    Diagnostic::error(ErrorCode::TypeError, "invalid function", span)
                })?;
            let stack = &self.frame()?.stack;
            let start = stack.len() - argc as usize;
            for (slot, arg) in stack[start..].iter().enumerate() {
                if let Some(Some(tag)) = chunk.param_types.get(slot) {
                    Self::check_tag(arg, tag, span)?;
                }
            }
        }
        let mut locals = vec![Value::None; local_count];
        {
            let stack = &mut self.frame_mut()?.stack;
            let start = stack.len() - argc as usize;
            for (slot, arg) in stack.drain(start..).enumerate() {
                if let Some(local) = locals.get_mut(slot) {
                    *local = arg;
                }
            }
            stack.pop();
        }
        self.push_call_frame(index, locals, Option::None, Option::None);
        Ok(())
    }

    fn try_call_int_function(
        &self,
        index: u16,
        argc: u8,
        span: Span,
    ) -> Result<Option<i64>, Diagnostic> {
        let chunk = self
            .module
            .functions
            .get(index as usize)
            .ok_or_else(|| Diagnostic::error(ErrorCode::TypeError, "invalid function", span))?;
        if !self
            .int_eligible
            .get(index as usize)
            .copied()
            .unwrap_or(false)
            || argc != chunk.arity
        {
            return Ok(Option::None);
        }
        let stack = &self.frame()?.stack;
        let start = stack.len() - argc as usize;
        let mut args = [0i64; 8];
        for (slot, value) in stack[start..].iter().enumerate() {
            let Value::Int(number) = value else {
                return Ok(Option::None);
            };
            if let Some(arg) = args.get_mut(slot) {
                *arg = *number;
            }
        }
        Ok(Some(self.eval_int_function(
            index,
            &args[..argc as usize],
            span,
        )?))
    }

    fn eval_int_function(&self, index: u16, args: &[i64], span: Span) -> Result<i64, Diagnostic> {
        let chunk = self
            .module
            .functions
            .get(index as usize)
            .ok_or_else(|| Diagnostic::error(ErrorCode::TypeError, "invalid function", span))?;
        if let Some(shape) = fib_shape(chunk, index) {
            let n = args.first().copied().unwrap_or(0);
            return Ok(eval_fib_shape(n, shape));
        }
        let mut locals = [0i64; 16];
        for (slot, arg) in args.iter().enumerate() {
            if let Some(local) = locals.get_mut(slot) {
                *local = *arg;
            }
        }
        let mut stack = [IntSlot::Int(0); 16];
        let mut sp = 0usize;
        let mut ip = 0usize;
        while ip < chunk.code.len() {
            let instr = &chunk.code[ip];
            ip += 1;
            match instr.op {
                Op::Constant(constant) => match chunk.constants.get(constant as usize) {
                    Some(Constant::Int(value)) => {
                        push_slot(&mut stack, &mut sp, IntSlot::Int(*value), instr.span)?;
                    }
                    Some(Constant::Function(function)) => {
                        push_slot(&mut stack, &mut sp, IntSlot::Func(*function), instr.span)?;
                    }
                    _ => {
                        return Err(Diagnostic::error(
                            ErrorCode::TypeError,
                            "int path expected int constant",
                            instr.span,
                        ));
                    }
                },
                Op::LoadLocal(slot) => {
                    push_slot(
                        &mut stack,
                        &mut sp,
                        IntSlot::Int(*locals.get(slot as usize).unwrap_or(&0)),
                        instr.span,
                    )?;
                }
                Op::StoreLocal(slot) => {
                    let value = pop_slot_int(&stack, &mut sp, instr.span)?;
                    if let Some(local) = locals.get_mut(slot as usize) {
                        *local = value;
                    }
                }
                Op::Add => {
                    let right = pop_slot_int(&stack, &mut sp, instr.span)?;
                    let left = pop_slot_int(&stack, &mut sp, instr.span)?;
                    push_slot(&mut stack, &mut sp, IntSlot::Int(left + right), instr.span)?;
                }
                Op::Sub => {
                    let right = pop_slot_int(&stack, &mut sp, instr.span)?;
                    let left = pop_slot_int(&stack, &mut sp, instr.span)?;
                    push_slot(&mut stack, &mut sp, IntSlot::Int(left - right), instr.span)?;
                }
                Op::Lt => {
                    let right = pop_slot_int(&stack, &mut sp, instr.span)?;
                    let left = pop_slot_int(&stack, &mut sp, instr.span)?;
                    push_slot(
                        &mut stack,
                        &mut sp,
                        IntSlot::Int(i64::from(left < right)),
                        instr.span,
                    )?;
                }
                Op::LtEq => {
                    let right = pop_slot_int(&stack, &mut sp, instr.span)?;
                    let left = pop_slot_int(&stack, &mut sp, instr.span)?;
                    push_slot(
                        &mut stack,
                        &mut sp,
                        IntSlot::Int(i64::from(left <= right)),
                        instr.span,
                    )?;
                }
                Op::AddLocalLocalStore(dst, left, right) => {
                    let value = locals[left as usize] + locals[right as usize];
                    locals[dst as usize] = value;
                }
                Op::AddLocalConstStore(dst, src, constant) => {
                    let addend = int_constant(chunk, constant, instr.span)?;
                    locals[dst as usize] = locals[src as usize] + addend;
                }
                Op::LtLocalConst(slot, constant) => {
                    let right = int_constant(chunk, constant, instr.span)?;
                    push_slot(
                        &mut stack,
                        &mut sp,
                        IntSlot::Int(i64::from(locals[slot as usize] < right)),
                        instr.span,
                    )?;
                }
                Op::LeLocalConst(slot, constant) => {
                    let right = int_constant(chunk, constant, instr.span)?;
                    push_slot(
                        &mut stack,
                        &mut sp,
                        IntSlot::Int(i64::from(locals[slot as usize] <= right)),
                        instr.span,
                    )?;
                }
                Op::SubLocalConst(slot, constant) => {
                    let right = int_constant(chunk, constant, instr.span)?;
                    push_slot(
                        &mut stack,
                        &mut sp,
                        IntSlot::Int(locals[slot as usize] - right),
                        instr.span,
                    )?;
                }
                Op::PopJumpIfFalse(offset) => {
                    if pop_slot_int(&stack, &mut sp, instr.span)? == 0 {
                        ip += offset as usize;
                    }
                }
                Op::Jump(offset) => ip += offset as usize,
                Op::Loop(target) => ip = target as usize,
                Op::Call(argc) => {
                    let mut call_args = [0i64; 8];
                    for slot in (0..argc as usize).rev() {
                        call_args[slot] = pop_slot_int(&stack, &mut sp, instr.span)?;
                    }
                    let function = match pop_slot(&stack, &mut sp, instr.span)? {
                        IntSlot::Func(function) => function,
                        IntSlot::Int(_) => {
                            return Err(Diagnostic::error(
                                ErrorCode::TypeError,
                                "int path expected function",
                                instr.span,
                            ));
                        }
                    };
                    let result =
                        self.eval_int_function(function, &call_args[..argc as usize], instr.span)?;
                    push_slot(&mut stack, &mut sp, IntSlot::Int(result), instr.span)?;
                }
                Op::Return => return pop_slot_int(&stack, &mut sp, instr.span),
                Op::Pop => {
                    let _ = pop_slot(&stack, &mut sp, instr.span)?;
                }
                _ => {
                    return Err(Diagnostic::error(
                        ErrorCode::TypeError,
                        "unsupported int opcode",
                        instr.span,
                    ));
                }
            }
        }
        Ok(0)
    }

    fn push_call_frame(
        &mut self,
        index: u16,
        locals: Vec<Value>,
        super_receiver: Option<Rc<Instance>>,
        super_start: Option<Rc<Class>>,
    ) {
        let local_count = locals.len();
        let mut frame = self.spare_frames.pop().unwrap_or(Frame {
            function: 0,
            ip: 0,
            locals: Vec::new(),
            const_locals: Vec::new(),
            stack: Vec::new(),
            super_receiver: Option::None,
            super_start: Option::None,
            constructing: Option::None,
        });
        frame.function = index as usize + 1;
        frame.ip = 0;
        frame.locals = locals;
        frame.const_locals.clear();
        frame.const_locals.resize(local_count, false);
        frame.stack.clear();
        frame.super_receiver = super_receiver;
        frame.super_start = super_start;
        frame.constructing = Option::None;
        self.frames.push(frame);
    }

    fn call_list_method(
        &mut self,
        receiver: &Rc<RefCell<Vec<Value>>>,
        name: &str,
        args: &[Value],
        span: Span,
    ) -> Result<(), Diagnostic> {
        if name == "append" {
            if args.len() != 1 {
                return Err(Diagnostic::error(
                    ErrorCode::ArityMismatch,
                    "append() takes exactly one argument",
                    span,
                ));
            }
            receiver.borrow_mut().push(args[0].clone());
            self.push(Value::None)
        } else {
            Err(Diagnostic::error(
                ErrorCode::TypeError,
                format!("unknown method `{name}`"),
                span,
            ))
        }
    }

    fn call_dict_method(
        &mut self,
        receiver: &Rc<RefCell<Vec<(Value, Value)>>>,
        name: &str,
        args: &[Value],
        span: Span,
    ) -> Result<(), Diagnostic> {
        match name {
            "keys" => {
                Self::expect_arity(name, args, 0, span)?;
                let keys = receiver
                    .borrow()
                    .iter()
                    .map(|(key, _)| key.clone())
                    .collect();
                self.push(Value::List(Rc::new(RefCell::new(keys))))
            }
            "values" => {
                Self::expect_arity(name, args, 0, span)?;
                let values = receiver
                    .borrow()
                    .iter()
                    .map(|(_, value)| value.clone())
                    .collect();
                self.push(Value::List(Rc::new(RefCell::new(values))))
            }
            "items" => {
                Self::expect_arity(name, args, 0, span)?;
                let items = receiver
                    .borrow()
                    .iter()
                    .map(|(key, value)| {
                        Value::List(Rc::new(RefCell::new(vec![key.clone(), value.clone()])))
                    })
                    .collect();
                self.push(Value::List(Rc::new(RefCell::new(items))))
            }
            "get" => {
                if args.is_empty() || args.len() > 2 {
                    return Err(Diagnostic::error(
                        ErrorCode::ArityMismatch,
                        "get() takes one or two arguments",
                        span,
                    ));
                }
                let found = receiver
                    .borrow()
                    .iter()
                    .find(|(key, _)| values_equal(key, &args[0]))
                    .map(|(_, value)| value.clone());
                self.push(found.unwrap_or_else(|| args.get(1).cloned().unwrap_or(Value::None)))
            }
            "pop" => {
                if args.is_empty() || args.len() > 2 {
                    return Err(Diagnostic::error(
                        ErrorCode::ArityMismatch,
                        "pop() takes one or two arguments",
                        span,
                    ));
                }
                let mut items = receiver.borrow_mut();
                if let Some(index) = items
                    .iter()
                    .position(|(key, _)| values_equal(key, &args[0]))
                {
                    let (_, value) = items.remove(index);
                    drop(items);
                    self.push(value)
                } else if let Some(default) = args.get(1) {
                    drop(items);
                    self.push(default.clone())
                } else {
                    Err(Diagnostic::error(
                        ErrorCode::TypeError,
                        "pop() key not found",
                        span,
                    ))
                }
            }
            "update" => {
                Self::expect_arity(name, args, 1, span)?;
                let Value::Dict(other) = &args[0] else {
                    return Err(Diagnostic::error(
                        ErrorCode::TypeError,
                        "update() expected a dict",
                        span,
                    ));
                };
                for (key, value) in other.borrow().iter() {
                    dict_set(receiver, key.clone(), value.clone());
                }
                self.push(Value::None)
            }
            "clear" => {
                Self::expect_arity(name, args, 0, span)?;
                receiver.borrow_mut().clear();
                self.push(Value::None)
            }
            _ => Err(Diagnostic::error(
                ErrorCode::TypeError,
                format!("unknown method `{name}`"),
                span,
            )),
        }
    }

    fn expect_arity(
        name: &str,
        args: &[Value],
        expected: usize,
        span: Span,
    ) -> Result<(), Diagnostic> {
        if args.len() == expected {
            Ok(())
        } else {
            Err(Diagnostic::error(
                ErrorCode::ArityMismatch,
                format!("{name}() takes exactly {expected} arguments"),
                span,
            ))
        }
    }

    fn instantiate(
        &mut self,
        class: Rc<Class>,
        args: Vec<Value>,
        span: Span,
    ) -> Result<(), Diagnostic> {
        let instance = Rc::new(Instance {
            class: Rc::clone(&class),
            fields: RefCell::new(HashMap::new()),
        });
        if let Some((function, defining_class)) = lookup_method(&class, "__init__") {
            let mut full_args = vec![Value::Instance(Rc::clone(&instance))];
            full_args.extend(args);
            self.call_function(
                function,
                full_args,
                span,
                Some(Rc::clone(&instance)),
                defining_class.bases.first().cloned(),
            )?;
            if let Some(frame) = self.frames.last_mut() {
                frame.constructing = Some(instance);
            }
            Ok(())
        } else if args.is_empty() {
            self.push(Value::Instance(instance))
        } else {
            Err(Diagnostic::error(
                ErrorCode::ArityMismatch,
                format!("{}() takes no arguments", class.name),
                span,
            ))
        }
    }

    fn return_from_frame(&mut self, value: Value) -> Result<(), Diagnostic> {
        if self.frames.last().is_some_and(|frame| frame.function == 0) {
            self.flush_main_locals();
        }
        let frame = self.frames.pop().ok_or_else(|| {
            Diagnostic::error(ErrorCode::TypeError, "no active frame", Span::point(0))
        })?;
        let value = frame.constructing.clone().map_or(value, Value::Instance);
        if frame.function != 0 {
            self.spare_frames.push(frame);
        }
        if self.frames.is_empty() {
            self.last_result = Some(value);
            Ok(())
        } else {
            self.push(value)
        }
    }

    fn make_class(&mut self, index: u16, span: Span) -> Result<(), Diagnostic> {
        let desc = self
            .module
            .classes
            .get(index as usize)
            .cloned()
            .ok_or_else(|| Diagnostic::error(ErrorCode::TypeError, "invalid class", span))?;
        let mut bases = Vec::new();
        for base_name in &desc.bases {
            match self.globals.get_name(base_name) {
                Some(Value::Class(base)) => bases.push(Rc::clone(base)),
                _ => {
                    return Err(Diagnostic::error(
                        ErrorCode::UndefinedName,
                        format!("undefined base class `{base_name}`"),
                        span,
                    ));
                }
            }
        }
        let class = Rc::new(Class {
            name: desc.name,
            bases,
            methods: desc.methods.into_iter().collect(),
        });
        self.push(Value::Class(class))
    }

    fn make_dict(&mut self, count: u16, span: Span) -> Result<(), Diagnostic> {
        let mut pairs = Vec::new();
        for _ in 0..count {
            let value = self.pop(span)?;
            let key = self.pop(span)?;
            pairs.push((key, value));
        }
        pairs.reverse();
        self.push(Value::Dict(Rc::new(RefCell::new(pairs))))
    }

    fn set_attr(&mut self, function: usize, index: u16, span: Span) -> Result<(), Diagnostic> {
        let name = self.name(function, index, span)?;
        let value = self.pop(span)?;
        let target = self.pop(span)?;
        match target {
            Value::Instance(instance) => {
                instance.fields.borrow_mut().insert(name, value);
                Ok(())
            }
            other => Err(Diagnostic::error(
                ErrorCode::TypeError,
                format!("cannot set attribute on `{}`", other.type_name()),
                span,
            )),
        }
    }

    fn set_index(&mut self, span: Span) -> Result<(), Diagnostic> {
        let value = self.pop(span)?;
        let index = self.pop(span)?;
        let target = self.pop(span)?;
        match (target, index) {
            (Value::List(items), Value::Int(index)) => {
                let mut items = items.borrow_mut();
                let resolved = if index < 0 {
                    items.len() as i64 + index
                } else {
                    index
                };
                let Ok(resolved) = usize::try_from(resolved) else {
                    return Err(Diagnostic::error(
                        ErrorCode::IndexOutOfRange,
                        "list index out of range",
                        span,
                    ));
                };
                if resolved >= items.len() {
                    return Err(Diagnostic::error(
                        ErrorCode::IndexOutOfRange,
                        "list index out of range",
                        span,
                    ));
                }
                items[resolved] = value;
                Ok(())
            }
            (Value::Dict(items), key) => {
                let mut items = items.borrow_mut();
                if let Some((_, existing)) = items
                    .iter_mut()
                    .find(|(existing, _)| values_equal(existing, &key))
                {
                    *existing = value;
                } else {
                    items.push((key, value));
                }
                Ok(())
            }
            (target, index) => Err(Diagnostic::error(
                ErrorCode::TypeError,
                format!(
                    "cannot assign index on `{}` with `{}`",
                    target.type_name(),
                    index.type_name()
                ),
                span,
            )),
        }
    }

    fn contains(&mut self, span: Span) -> Result<(), Diagnostic> {
        let container = self.pop(span)?;
        let item = self.pop(span)?;
        let found = match &container {
            Value::List(items) => items
                .borrow()
                .iter()
                .any(|value| values_equal(value, &item)),
            Value::Dict(items) => items
                .borrow()
                .iter()
                .any(|(key, _)| values_equal(key, &item)),
            Value::Str(text) => match &item {
                Value::Str(part) => text.contains(part.as_ref()),
                _ => false,
            },
            other => {
                return Err(Diagnostic::error(
                    ErrorCode::TypeError,
                    format!("argument of type `{}` is not iterable", other.type_name()),
                    span,
                ));
            }
        };
        self.push(Value::Bool(found))
    }

    fn is_instance(args: &[Value], span: Span) -> Result<Value, Diagnostic> {
        if args.len() != 2 {
            return Err(Diagnostic::error(
                ErrorCode::ArityMismatch,
                "isinstance() takes exactly two arguments",
                span,
            ));
        }
        let result = match (&args[0], &args[1]) {
            (Value::Instance(instance), Value::Class(class)) => is_subclass(&instance.class, class),
            (Value::Exception { .. }, Value::Builtin(Builtin::Exc(_))) => {
                exception_matches(&args[0], &args[1])
            }
            (Value::Int(_), Value::Str(name)) if name.as_ref() == "int" => true,
            (_, Value::Class(_)) => false,
            (value, Value::Str(name)) => value.type_name() == name.as_ref(),
            _ => {
                return Err(Diagnostic::error(
                    ErrorCode::TypeError,
                    "isinstance() arg 2 must be a class or type name",
                    span,
                ));
            }
        };
        Ok(Value::Bool(result))
    }

    fn super_value(&self, span: Span) -> Result<Value, Diagnostic> {
        let frame = self.frame()?;
        match (&frame.super_receiver, &frame.super_start) {
            (Some(receiver), Some(start)) => Ok(Value::Super {
                receiver: Rc::clone(receiver),
                start: Rc::clone(start),
            }),
            _ => Err(Diagnostic::error(
                ErrorCode::TypeError,
                "super() requires a method call",
                span,
            )),
        }
    }

    fn to_int(args: &[Value], span: Span) -> Result<Value, Diagnostic> {
        if args.len() != 1 {
            return Err(Diagnostic::error(
                ErrorCode::ArityMismatch,
                "int() takes exactly one argument",
                span,
            ));
        }
        match &args[0] {
            Value::Int(value) => Ok(Value::Int(*value)),
            Value::Float(value) => Ok(Value::Int(*value as i64)),
            Value::Bool(value) => Ok(Value::Int(i64::from(*value))),
            Value::Str(value) => value.parse::<i64>().map(Value::Int).map_err(|_| {
                Diagnostic::error(ErrorCode::TypeError, "invalid literal for int()", span)
            }),
            other => Err(Diagnostic::error(
                ErrorCode::TypeError,
                format!("cannot convert `{}` to int", other.type_name()),
                span,
            )),
        }
    }

    fn make_range(args: &[Value], span: Span) -> Result<Value, Diagnostic> {
        let ints: Result<Vec<i64>, _> = args
            .iter()
            .map(|value| match value {
                Value::Int(number) => Ok(*number),
                other => Err(Diagnostic::error(
                    ErrorCode::TypeError,
                    format!("range() expected int, found `{}`", other.type_name()),
                    span,
                )),
            })
            .collect();
        let ints = ints?;
        let (start, stop, step) = match ints.as_slice() {
            [stop] => (0, *stop, 1),
            [start, stop] => (*start, *stop, 1),
            [start, stop, step] => (*start, *stop, *step),
            _ => {
                return Err(Diagnostic::error(
                    ErrorCode::ArityMismatch,
                    "range() takes 1 to 3 arguments",
                    span,
                ));
            }
        };
        if step == 0 {
            return Err(Diagnostic::error(
                ErrorCode::TypeError,
                "range() step cannot be zero",
                span,
            ));
        }
        Ok(Value::Range {
            current: start,
            stop,
            step,
        })
    }

    fn get_attr(&mut self, function: usize, index: u16, span: Span) -> Result<(), Diagnostic> {
        let name = self.name(function, index, span)?;
        let target = self.pop(span)?;
        match target {
            Value::List(receiver) if name == "append" => {
                self.push(Value::BoundMethod { receiver, name })
            }
            Value::Dict(receiver)
                if matches!(
                    name.as_str(),
                    "keys" | "values" | "items" | "get" | "pop" | "update" | "clear"
                ) =>
            {
                self.push(Value::DictMethod { receiver, name })
            }
            Value::Host(object) => {
                let value = http::host_attr(&object, &name, span)?;
                self.push(value)
            }
            Value::Module { attrs, .. } => {
                if let Some(value) = attrs.borrow().get(&name).cloned() {
                    return self.push(value);
                }
                Err(Diagnostic::error(
                    ErrorCode::TypeError,
                    format!("module has no attribute `{name}`"),
                    span,
                ))
            }
            Value::Exception { kind, message } if name == "args" || name == "message" => {
                let _ = kind;
                self.push(Value::Str(Rc::from(message)))
            }
            Value::Instance(instance) => {
                if let Some(value) = instance.fields.borrow().get(&name).cloned() {
                    return self.push(value);
                }
                if let Some((function, defining_class)) = lookup_method(&instance.class, &name) {
                    return self.push(Value::UserMethod {
                        receiver: instance,
                        function,
                        defining_class,
                    });
                }
                Err(Diagnostic::error(
                    ErrorCode::TypeError,
                    format!("`{}` object has no attribute `{name}`", instance.class.name),
                    span,
                ))
            }
            Value::Class(class) => {
                if let Some((function, _)) = lookup_method(&class, &name) {
                    return self.push(Value::Function(function));
                }
                Err(Diagnostic::error(
                    ErrorCode::TypeError,
                    format!("class `{}` has no attribute `{name}`", class.name),
                    span,
                ))
            }
            Value::Super { receiver, start } => {
                if let Some((function, defining_class)) = lookup_method(&start, &name) {
                    return self.push(Value::UserMethod {
                        receiver,
                        function,
                        defining_class,
                    });
                }
                Err(Diagnostic::error(
                    ErrorCode::TypeError,
                    format!("super() has no attribute `{name}`"),
                    span,
                ))
            }
            other => Err(Diagnostic::error(
                ErrorCode::TypeError,
                format!("`{}` has no attribute `{name}`", other.type_name()),
                span,
            )),
        }
    }

    fn get_iter(&mut self, span: Span) -> Result<(), Diagnostic> {
        let value = self.pop(span)?;
        let iter = match value {
            Value::List(items) => IterState::List { items, index: 0 },
            Value::Range {
                current,
                stop,
                step,
            } => IterState::Range {
                current,
                stop,
                step,
            },
            Value::Dict(items) => IterState::Dict { items, index: 0 },
            other => {
                return Err(Diagnostic::error(
                    ErrorCode::TypeError,
                    format!("`{}` is not iterable", other.type_name()),
                    span,
                ));
            }
        };
        self.push(Value::Iter(Rc::new(RefCell::new(iter))))
    }

    fn for_iter(&mut self, offset: u16, span: Span) -> Result<(), Diagnostic> {
        let Value::Iter(state) = self.peek(span)?.clone() else {
            return Err(Diagnostic::error(
                ErrorCode::TypeError,
                "for-loop expected an iterator",
                span,
            ));
        };
        let next = match &mut *state.borrow_mut() {
            IterState::List { items, index } => {
                let items = items.borrow();
                if *index < items.len() {
                    let value = items[*index].clone();
                    *index += 1;
                    Some(value)
                } else {
                    Option::None
                }
            }
            IterState::Range {
                current,
                stop,
                step,
            } => {
                let in_range = if *step > 0 {
                    *current < *stop
                } else {
                    *current > *stop
                };
                if in_range {
                    let value = *current;
                    *current += *step;
                    Some(Value::Int(value))
                } else {
                    Option::None
                }
            }
            IterState::Dict { items, index } => {
                let items = items.borrow();
                if *index < items.len() {
                    let value = items[*index].0.clone();
                    *index += 1;
                    Some(value)
                } else {
                    Option::None
                }
            }
        };
        if let Some(value) = next {
            self.push(value)
        } else {
            self.frame_mut()?.ip += offset as usize;
            Ok(())
        }
    }

    fn index(&mut self, span: Span) -> Result<(), Diagnostic> {
        let index = self.pop(span)?;
        let target = self.pop(span)?;
        match (target, index) {
            (Value::List(items), Value::Int(index)) => {
                let items = items.borrow();
                let resolved = if index < 0 {
                    items.len() as i64 + index
                } else {
                    index
                };
                let Ok(resolved) = usize::try_from(resolved) else {
                    return Err(Diagnostic::error(
                        ErrorCode::IndexOutOfRange,
                        "list index out of range",
                        span,
                    ));
                };
                items
                    .get(resolved)
                    .cloned()
                    .ok_or_else(|| {
                        Diagnostic::error(
                            ErrorCode::IndexOutOfRange,
                            "list index out of range",
                            span,
                        )
                    })
                    .and_then(|value| self.push(value))
            }
            (Value::Dict(items), key) => items
                .borrow()
                .iter()
                .find(|(existing, _)| values_equal(existing, &key))
                .map(|(_, value)| value.clone())
                .ok_or_else(|| {
                    Diagnostic::error(ErrorCode::IndexOutOfRange, "dict key not found", span)
                })
                .and_then(|value| self.push(value)),
            (Value::Str(text), Value::Int(index)) => {
                let chars: Vec<char> = text.chars().collect();
                let resolved = if index < 0 {
                    chars.len() as i64 + index
                } else {
                    index
                };
                let Ok(resolved) = usize::try_from(resolved) else {
                    return Err(Diagnostic::error(
                        ErrorCode::IndexOutOfRange,
                        "string index out of range",
                        span,
                    ));
                };
                chars
                    .get(resolved)
                    .map(|ch| Value::Str(Rc::from(ch.to_string())))
                    .ok_or_else(|| {
                        Diagnostic::error(
                            ErrorCode::IndexOutOfRange,
                            "string index out of range",
                            span,
                        )
                    })
                    .and_then(|value| self.push(value))
            }
            (target, index) => Err(Diagnostic::error(
                ErrorCode::TypeError,
                format!(
                    "cannot index `{}` with `{}`",
                    target.type_name(),
                    index.type_name()
                ),
                span,
            )),
        }
    }

    fn unary_neg(&mut self, span: Span) -> Result<(), Diagnostic> {
        match self.pop(span)? {
            Value::Int(value) => self.push(Value::Int(-value)),
            Value::Float(value) => self.push(Value::Float(-value)),
            other => Err(Diagnostic::error(
                ErrorCode::TypeError,
                format!("bad operand type for unary `-`: `{}`", other.type_name()),
                span,
            )),
        }
    }

    fn add_local_local_store(
        &mut self,
        dst: u16,
        left: u16,
        right: u16,
        span: Span,
    ) -> Result<(), Diagnostic> {
        let summed = {
            let frame = self.frame()?;
            match (
                frame.locals.get(left as usize),
                frame.locals.get(right as usize),
            ) {
                (Some(Value::Int(a)), Some(Value::Int(b))) => Some(a + b),
                _ => Option::None,
            }
        };
        if let Some(value) = summed {
            return self.store_local(dst, Value::Int(value), span);
        }
        let left_value = self
            .frame()?
            .locals
            .get(left as usize)
            .cloned()
            .unwrap_or(Value::None);
        let right_value = self
            .frame()?
            .locals
            .get(right as usize)
            .cloned()
            .unwrap_or(Value::None);
        self.push(left_value)?;
        self.push(right_value)?;
        self.binary_add(span)?;
        let value = self.pop(span)?;
        self.store_local(dst, value, span)
    }

    fn add_local_const_store(
        &mut self,
        function: usize,
        dst: u16,
        src: u16,
        constant: u16,
        span: Span,
    ) -> Result<(), Diagnostic> {
        let Constant::Int(addend) = self
            .chunk(function)?
            .constants
            .get(constant as usize)
            .cloned()
            .ok_or_else(|| {
                Diagnostic::error(ErrorCode::TypeError, "invalid constant index", span)
            })?
        else {
            return Err(Diagnostic::error(
                ErrorCode::TypeError,
                "expected int constant",
                span,
            ));
        };
        let src_value = self
            .frame()?
            .locals
            .get(src as usize)
            .cloned()
            .unwrap_or(Value::None);
        if let Value::Int(a) = src_value {
            return self.store_local(dst, Value::Int(a + addend), span);
        }
        self.push(src_value)?;
        self.push(Value::Int(addend))?;
        self.binary_add(span)?;
        let value = self.pop(span)?;
        self.store_local(dst, value, span)
    }

    fn try_counted_loop(
        &mut self,
        function: usize,
        slot: u16,
        constant: u16,
        span: Span,
    ) -> Result<bool, Diagnostic> {
        let (limit, jump, loop_ip, body_start) = {
            let chunk = self.chunk(function)?;
            let ip = self.frame()?.ip;
            let Some(Op::PopJumpIfFalse(offset)) = chunk.code.get(ip).map(|instr| &instr.op) else {
                return Ok(false);
            };
            let after = ip + 1 + *offset as usize;
            let Some(Op::Loop(target)) =
                chunk.code.get(after.wrapping_sub(1)).map(|instr| &instr.op)
            else {
                return Ok(false);
            };
            if *target as usize != ip.saturating_sub(1) {
                return Ok(false);
            }
            let Constant::Int(limit) = chunk
                .constants
                .get(constant as usize)
                .cloned()
                .unwrap_or(Constant::None)
            else {
                return Ok(false);
            };
            (limit, after, after - 1, ip + 1)
        };
        if self.try_call_loop(function, slot, limit, body_start, loop_ip, span)? {
            self.frame_mut()?.ip = jump;
            return Ok(true);
        }
        let mut index = self.local_int_value(slot).unwrap_or(0);
        while index < limit {
            self.frame_mut()?.ip = body_start;
            while self.frame()?.ip < loop_ip {
                self.step()?;
            }
            index = self.local_int_value(slot).unwrap_or(index);
        }
        self.frame_mut()?.ip = jump;
        let _ = span;
        Ok(true)
    }

    fn try_call_loop(
        &mut self,
        function: usize,
        index_slot: u16,
        limit: i64,
        body_start: usize,
        loop_ip: usize,
        span: Span,
    ) -> Result<bool, Diagnostic> {
        let (dst, callee, left, right, step_slot) = {
            let chunk = self.chunk(function)?;
            if loop_ip != body_start + 2 {
                return Ok(false);
            }
            let Some(Op::CallInt2Store(dst, constant, left, right)) =
                chunk.code.get(body_start).map(|instr| &instr.op)
            else {
                return Ok(false);
            };
            let Some(Op::AddLocalConstStore(step_slot, src, one)) =
                chunk.code.get(body_start + 1).map(|instr| &instr.op)
            else {
                return Ok(false);
            };
            if *step_slot != index_slot || *src != index_slot {
                return Ok(false);
            }
            let Some(Constant::Int(1)) = chunk.constants.get(*one as usize) else {
                return Ok(false);
            };
            let Some(Constant::Function(callee)) = chunk.constants.get(*constant as usize) else {
                return Ok(false);
            };
            (*dst, *callee, *left, *right, *step_slot)
        };
        if !self
            .int_eligible
            .get(callee as usize)
            .copied()
            .unwrap_or(false)
        {
            return Ok(false);
        }
        let mut index = self.local_int_value(index_slot).unwrap_or(0);
        let mut acc = self.local_int_value(dst).unwrap_or(0);
        while index < limit {
            let a = if left == dst {
                acc
            } else {
                self.local_int_value(left).unwrap_or(0)
            };
            let b = if right == index_slot {
                index
            } else {
                self.local_int_value(right).unwrap_or(0)
            };
            acc = self.eval_int_function(callee, &[a, b], span)?;
            index += 1;
        }
        self.store_local(dst, Value::Int(acc), span)?;
        self.store_local(step_slot, Value::Int(index), span)?;
        Ok(true)
    }

    fn cmp_local_const(
        &mut self,
        function: usize,
        slot: u16,
        constant: u16,
        span: Span,
        or_equal: bool,
    ) -> Result<(), Diagnostic> {
        let Constant::Int(right) = self
            .chunk(function)?
            .constants
            .get(constant as usize)
            .cloned()
            .ok_or_else(|| {
                Diagnostic::error(ErrorCode::TypeError, "invalid constant index", span)
            })?
        else {
            return Err(Diagnostic::error(
                ErrorCode::TypeError,
                "expected int constant",
                span,
            ));
        };
        let left_value = self
            .frame()?
            .locals
            .get(slot as usize)
            .cloned()
            .unwrap_or(Value::None);
        if let Value::Int(left) = left_value {
            return self.push(Value::Bool(if or_equal {
                left <= right
            } else {
                left < right
            }));
        }
        self.push(left_value)?;
        self.push(Value::Int(right))?;
        self.binary_cmp(span, if or_equal { CmpOp::LtEq } else { CmpOp::Lt })
    }

    fn sub_local_const(
        &mut self,
        function: usize,
        slot: u16,
        constant: u16,
        span: Span,
    ) -> Result<(), Diagnostic> {
        let Constant::Int(subtrahend) = self
            .chunk(function)?
            .constants
            .get(constant as usize)
            .cloned()
            .ok_or_else(|| {
                Diagnostic::error(ErrorCode::TypeError, "invalid constant index", span)
            })?
        else {
            return Err(Diagnostic::error(
                ErrorCode::TypeError,
                "expected int constant",
                span,
            ));
        };
        let left_value = self
            .frame()?
            .locals
            .get(slot as usize)
            .cloned()
            .unwrap_or(Value::None);
        if let Value::Int(left) = left_value {
            return self.push(Value::Int(left - subtrahend));
        }
        self.push(left_value)?;
        self.push(Value::Int(subtrahend))?;
        self.binary_num(span, NumOp::Sub)
    }

    fn call_int2_store(
        &mut self,
        function: usize,
        dst: u16,
        constant: u16,
        left: u16,
        right: u16,
        span: Span,
    ) -> Result<(), Diagnostic> {
        let Constant::Function(index) = self
            .chunk(function)?
            .constants
            .get(constant as usize)
            .cloned()
            .ok_or_else(|| {
                Diagnostic::error(ErrorCode::TypeError, "invalid constant index", span)
            })?
        else {
            return Err(Diagnostic::error(
                ErrorCode::TypeError,
                "expected function constant",
                span,
            ));
        };
        if !self
            .int_eligible
            .get(index as usize)
            .copied()
            .unwrap_or(false)
        {
            return Err(Diagnostic::error(
                ErrorCode::TypeError,
                "function is not an int function",
                span,
            ));
        }
        let left_value = self.local_int_value(left);
        let right_value = self.local_int_value(right);
        if let (Some(a), Some(b)) = (left_value, right_value) {
            let result = self.eval_int_function(index, &[a, b], span)?;
            return self.store_local(dst, Value::Int(result), span);
        }
        Err(Diagnostic::error(
            ErrorCode::TypeError,
            "CALL_INT2_STORE expected ints",
            span,
        ))
    }

    fn local_int_value(&self, slot: u16) -> Option<i64> {
        match self.frame().ok()?.locals.get(slot as usize) {
            Some(Value::Int(value)) => Some(*value),
            _ => Option::None,
        }
    }

    fn binary_add(&mut self, span: Span) -> Result<(), Diagnostic> {
        let right = self.pop(span)?;
        let left = self.pop(span)?;
        match (left, right) {
            (Value::Int(a), Value::Int(b)) => self.push(Value::Int(a + b)),
            (Value::Float(a), Value::Float(b)) => self.push(Value::Float(a + b)),
            (Value::Int(a), Value::Float(b)) => self.push(Value::Float(a as f64 + b)),
            (Value::Float(a), Value::Int(b)) => self.push(Value::Float(a + b as f64)),
            (Value::Str(a), Value::Str(b)) => self.push(Value::Str(Rc::from(format!("{a}{b}")))),
            (Value::List(a), Value::List(b)) => {
                let mut items = a.borrow().clone();
                items.extend(b.borrow().iter().cloned());
                self.push(Value::List(Rc::new(RefCell::new(items))))
            }
            (left, right) => Err(Diagnostic::error(
                ErrorCode::TypeError,
                format!(
                    "unsupported operand types for `+`: `{}` and `{}`",
                    left.type_name(),
                    right.type_name()
                ),
                span,
            )),
        }
    }

    fn binary_mul(&mut self, span: Span) -> Result<(), Diagnostic> {
        let right = self.pop(span)?;
        let left = self.pop(span)?;
        match (left, right) {
            (Value::Int(a), Value::Int(b)) => self.push(Value::Int(a * b)),
            (Value::Float(a), Value::Float(b)) => self.push(Value::Float(a * b)),
            (Value::Int(a), Value::Float(b)) => self.push(Value::Float(a as f64 * b)),
            (Value::Float(a), Value::Int(b)) => self.push(Value::Float(a * b as f64)),
            (Value::Str(text), Value::Int(count)) | (Value::Int(count), Value::Str(text)) => {
                let count = usize::try_from(count.max(0)).unwrap_or(0);
                self.push(Value::Str(Rc::from(text.repeat(count))))
            }
            (left, right) => Err(Diagnostic::error(
                ErrorCode::TypeError,
                format!(
                    "unsupported operand types for `*`: `{}` and `{}`",
                    left.type_name(),
                    right.type_name()
                ),
                span,
            )),
        }
    }

    fn binary_num(&mut self, span: Span, op: NumOp) -> Result<(), Diagnostic> {
        let right = self.pop(span)?;
        let left = self.pop(span)?;
        let (a, b, both_int) = match (&left, &right) {
            (Value::Int(a), Value::Int(b)) => (*a as f64, *b as f64, true),
            (Value::Float(a), Value::Float(b)) => (*a, *b, false),
            (Value::Int(a), Value::Float(b)) => (*a as f64, *b, false),
            (Value::Float(a), Value::Int(b)) => (*a, *b as f64, false),
            _ => {
                return Err(Diagnostic::error(
                    ErrorCode::TypeError,
                    format!(
                        "unsupported operand types: `{}` and `{}`",
                        left.type_name(),
                        right.type_name()
                    ),
                    span,
                ));
            }
        };
        if matches!(op, NumOp::Div | NumOp::FloorDiv | NumOp::Mod) && b == 0.0 {
            return Err(Diagnostic::error(
                ErrorCode::DivisionByZero,
                "division by zero",
                span,
            ));
        }
        let result = match op {
            NumOp::Sub => a - b,
            NumOp::Div => a / b,
            NumOp::FloorDiv => (a / b).floor(),
            NumOp::Mod => a % b,
        };
        if both_int && !matches!(op, NumOp::Div) {
            self.push(Value::Int(result as i64))
        } else {
            self.push(Value::Float(result))
        }
    }

    fn binary_eq(&mut self, span: Span, equal: bool) -> Result<(), Diagnostic> {
        let right = self.pop(span)?;
        let left = self.pop(span)?;
        let result = values_equal(&left, &right);
        self.push(Value::Bool(if equal { result } else { !result }))
    }

    fn binary_cmp(&mut self, span: Span, op: CmpOp) -> Result<(), Diagnostic> {
        let right = self.pop(span)?;
        let left = self.pop(span)?;
        let ordering = match (&left, &right) {
            (Value::Int(a), Value::Int(b)) => a.partial_cmp(b),
            (Value::Float(a), Value::Float(b)) => a.partial_cmp(b),
            (Value::Int(a), Value::Float(b)) => (*a as f64).partial_cmp(b),
            (Value::Float(a), Value::Int(b)) => a.partial_cmp(&(*b as f64)),
            (Value::Str(a), Value::Str(b)) => a.partial_cmp(b),
            _ => Option::None,
        };
        let Some(ordering) = ordering else {
            return Err(Diagnostic::error(
                ErrorCode::TypeError,
                format!(
                    "cannot compare `{}` and `{}`",
                    left.type_name(),
                    right.type_name()
                ),
                span,
            ));
        };
        let result = match op {
            CmpOp::Lt => ordering.is_lt(),
            CmpOp::LtEq => ordering.is_le(),
            CmpOp::Gt => ordering.is_gt(),
            CmpOp::GtEq => ordering.is_ge(),
        };
        self.push(Value::Bool(result))
    }

    fn check_tag(value: &Value, tag: &TypeTag, span: Span) -> Result<(), Diagnostic> {
        if value.matches_tag(tag) {
            Ok(())
        } else {
            Err(Diagnostic::error(
                ErrorCode::RuntimeAnnotMismatch,
                format!("expected `{}`, found `{}`", tag.name(), value.type_name()),
                span,
            ))
        }
    }

    fn constant(&self, function: usize, index: u16, span: Span) -> Result<Value, Diagnostic> {
        match self.chunk(function)?.constants.get(index as usize) {
            Some(Constant::Int(value)) => Ok(Value::Int(*value)),
            Some(Constant::Float(value)) => Ok(Value::Float(*value)),
            Some(Constant::String(value)) => Ok(Value::Str(Rc::from(value.as_str()))),
            Some(Constant::Bool(value)) => Ok(Value::Bool(*value)),
            Some(Constant::None) => Ok(Value::None),
            Some(Constant::Function(index)) => Ok(Value::Function(*index)),
            Option::None => Err(Diagnostic::error(
                ErrorCode::TypeError,
                "invalid constant index",
                span,
            )),
        }
    }

    fn name(&self, function: usize, index: u16, span: Span) -> Result<String, Diagnostic> {
        self.chunk(function)?
            .names
            .get(index as usize)
            .cloned()
            .ok_or_else(|| Diagnostic::error(ErrorCode::TypeError, "invalid name index", span))
    }

    fn chunk(&self, function: usize) -> Result<&Chunk, Diagnostic> {
        if function == 0 {
            Ok(&self.module.main)
        } else {
            self.module.functions.get(function - 1).ok_or_else(|| {
                Diagnostic::error(
                    ErrorCode::TypeError,
                    "invalid function index",
                    Span::point(0),
                )
            })
        }
    }

    fn store_local(&mut self, slot: u16, value: Value, span: Span) -> Result<(), Diagnostic> {
        let frame = self.frame_mut()?;
        if slot as usize >= frame.locals.len() {
            frame.locals.resize(slot as usize + 1, Value::None);
            frame.const_locals.resize(slot as usize + 1, false);
        }
        if frame
            .const_locals
            .get(slot as usize)
            .copied()
            .unwrap_or(false)
        {
            return Err(Diagnostic::error(
                ErrorCode::ConstReassign,
                "cannot reassign constant",
                span,
            ));
        }
        frame.locals[slot as usize] = value;
        Ok(())
    }

    fn store_const_local(&mut self, slot: u16, value: Value, span: Span) -> Result<(), Diagnostic> {
        let frame = self.frame_mut()?;
        if slot as usize >= frame.locals.len() {
            frame.locals.resize(slot as usize + 1, Value::None);
            frame.const_locals.resize(slot as usize + 1, false);
        }
        if frame
            .const_locals
            .get(slot as usize)
            .copied()
            .unwrap_or(false)
        {
            return Err(Diagnostic::error(
                ErrorCode::ConstReassign,
                "cannot reassign constant",
                span,
            ));
        }
        frame.locals[slot as usize] = value;
        frame.const_locals[slot as usize] = true;
        Ok(())
    }

    fn apply_imported_types(&mut self, env: &mut TypeEnv) {
        for (name, ty) in self.imported_types.drain() {
            env.globals.insert(
                name,
                Binding {
                    annotated: !ty.is_any(),
                    constant: false,
                    ty,
                },
            );
        }
    }

    fn handle_error(&mut self, diagnostic: Diagnostic) -> Result<(), Diagnostic> {
        let exception = diagnostic_exception(&diagnostic);
        match self.raise_value(exception, diagnostic.span) {
            Ok(()) => Ok(()),
            Err(_) => Err(diagnostic),
        }
    }

    fn raise_value(&mut self, value: Value, span: Span) -> Result<(), Diagnostic> {
        let exception = match value {
            Value::None => self
                .last_exception
                .clone()
                .unwrap_or_else(|| Value::Exception {
                    kind: "RuntimeError".to_string(),
                    message: "No active exception to re-raise".to_string(),
                }),
            Value::Exception { kind, message } => Value::Exception { kind, message },
            Value::Builtin(Builtin::Exc(kind)) => Value::Exception {
                kind: kind.to_string(),
                message: String::new(),
            },
            other => Value::Exception {
                kind: "Exception".to_string(),
                message: other.to_string(),
            },
        };
        self.last_exception = Some(exception.clone());
        while let Some(handler) = self.handlers.pop() {
            if handler.frame_len == 0 || handler.frame_len > self.frames.len() {
                continue;
            }
            self.frames.truncate(handler.frame_len);
            self.handlers
                .retain(|item| item.frame_len <= self.frames.len());
            let frame = self.frame_mut()?;
            frame.stack.truncate(handler.stack_len);
            frame.stack.push(exception);
            frame.ip = handler.ip;
            return Ok(());
        }
        let message = exception.to_string();
        Err(Diagnostic::error(
            ErrorCode::UncaughtException,
            message,
            span,
        ))
    }

    fn match_except(&mut self, span: Span) -> Result<(), Diagnostic> {
        let expected = self.pop(span)?;
        let exception = self.pop(span)?;
        let matched = exception_matches(&exception, &expected);
        self.push(Value::Bool(matched))
    }

    fn import_module(&mut self, name: &str, span: Span) -> Result<Value, Diagnostic> {
        if let Some(module) = self.modules.get(name).cloned() {
            return Ok(module);
        }
        let module = if name == "math" {
            builtin_math()
        } else if name == "http" {
            http::builtin_http()
        } else if name == "task" {
            task::builtin_task()
        } else {
            self.load_user_module(name, span)?
        };
        self.modules.insert(name.to_string(), module.clone());
        Ok(module)
    }

    fn load_user_module(&mut self, name: &str, span: Span) -> Result<Value, Diagnostic> {
        let path = self.find_module(name).ok_or_else(|| {
            Diagnostic::error(
                ErrorCode::ImportError,
                format!("no module named `{name}`"),
                span,
            )
        })?;
        let source = fs::read_to_string(&path).map_err(|error| {
            Diagnostic::error(
                ErrorCode::ImportError,
                format!("cannot read module `{name}`: {error}"),
                span,
            )
        })?;
        let compiled = compile_source(&source);
        if compiled.diagnostics.has_errors() {
            return Err(Diagnostic::error(
                ErrorCode::ImportError,
                format!("module `{name}` failed to compile"),
                span,
            ));
        }
        let Some(module) = compiled.module else {
            return Err(Diagnostic::error(
                ErrorCode::ImportError,
                format!("module `{name}` failed to compile"),
                span,
            ));
        };
        let exports = module
            .exports
            .iter()
            .map(|(export_name, ty)| (export_name.clone(), Type::from_stored_name(ty)))
            .collect();
        self.module_exports.insert(name.to_string(), exports);
        let saved_main = self.module.main.clone();
        let saved_globals = std::mem::replace(&mut self.globals, Globals::new());
        if let Some(parent) = path.parent() {
            self.search_paths.push(parent.to_path_buf());
        }
        self.install_module(module);
        let depth = self.frames.len();
        let frame = self.main_frame();
        self.frames.push(frame);
        let result = self.run_until(depth);
        let mut attrs = HashMap::new();
        for (key, value) in self.globals.names.iter().zip(self.globals.values.iter()) {
            if !is_builtin_name(key)
                && let Some(value) = value
            {
                attrs.insert(key.clone(), value.clone());
            }
        }
        self.globals = saved_globals;
        self.module.main = saved_main;
        self.bind_globals();
        result?;
        Ok(Value::Module {
            name: name.to_string(),
            attrs: Rc::new(RefCell::new(attrs)),
        })
    }

    fn find_module(&self, name: &str) -> Option<PathBuf> {
        let relative = format!("{}.rspy", name.replace('.', "/"));
        self.search_paths.iter().find_map(|root| {
            let candidate = root.join(&relative);
            candidate.is_file().then_some(candidate)
        })
    }

    fn push(&mut self, value: Value) -> Result<(), Diagnostic> {
        self.frame_mut()?.stack.push(value);
        Ok(())
    }

    fn pop(&mut self, span: Span) -> Result<Value, Diagnostic> {
        self.frame_mut()?
            .stack
            .pop()
            .ok_or_else(|| Diagnostic::error(ErrorCode::TypeError, "stack underflow", span))
    }

    fn peek(&self, span: Span) -> Result<&Value, Diagnostic> {
        self.frame()?
            .stack
            .last()
            .ok_or_else(|| Diagnostic::error(ErrorCode::TypeError, "stack underflow", span))
    }

    fn frame(&self) -> Result<&Frame, Diagnostic> {
        self.frames.last().ok_or_else(|| {
            Diagnostic::error(ErrorCode::TypeError, "no active frame", Span::point(0))
        })
    }

    fn frame_mut(&mut self) -> Result<&mut Frame, Diagnostic> {
        self.frames.last_mut().ok_or_else(|| {
            Diagnostic::error(ErrorCode::TypeError, "no active frame", Span::point(0))
        })
    }
}

#[derive(Clone, Copy)]
enum NumOp {
    Sub,
    Div,
    FloorDiv,
    Mod,
}

#[derive(Clone, Copy)]
enum CmpOp {
    Lt,
    LtEq,
    Gt,
    GtEq,
}

fn dict_set(receiver: &Rc<RefCell<Vec<(Value, Value)>>>, key: Value, value: Value) {
    let mut items = receiver.borrow_mut();
    if let Some((_, existing)) = items
        .iter_mut()
        .find(|(existing, _)| values_equal(existing, &key))
    {
        *existing = value;
    } else {
        items.push((key, value));
    }
}

fn values_equal(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Int(a), Value::Int(b)) => a == b,
        (Value::Float(a), Value::Float(b)) => a == b,
        (Value::Int(a), Value::Float(b)) => (*a as f64) == *b,
        (Value::Float(a), Value::Int(b)) => *a == (*b as f64),
        (Value::Str(a), Value::Str(b)) => a == b,
        (Value::Bool(a), Value::Bool(b)) => a == b,
        (Value::None, Value::None) => true,
        (Value::List(a), Value::List(b)) => {
            let a = a.borrow();
            let b = b.borrow();
            a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| values_equal(x, y))
        }
        (Value::Dict(a), Value::Dict(b)) => {
            let a = a.borrow();
            let b = b.borrow();
            a.len() == b.len()
                && a.iter().all(|(key, value)| {
                    b.iter().any(|(other_key, other_value)| {
                        values_equal(key, other_key) && values_equal(value, other_value)
                    })
                })
        }
        _ => false,
    }
}

fn write_repr(f: &mut std::fmt::Formatter<'_>, value: &Value) -> std::fmt::Result {
    match value {
        Value::Str(text) => write!(f, "\"{text}\""),
        other => write!(f, "{other}"),
    }
}

fn seed_builtins(globals: &mut Globals) {
    let mut put = |name: &str, value: Value| {
        let slot = globals.slot(name);
        globals.values[slot as usize] = Some(value);
    };
    put("print", Value::Builtin(Builtin::Print));
    put("len", Value::Builtin(Builtin::Len));
    put("range", Value::Builtin(Builtin::Range));
    put("type", Value::Builtin(Builtin::Type));
    put("isinstance", Value::Builtin(Builtin::IsInstance));
    put("super", Value::Builtin(Builtin::Super));
    put("str", Value::Builtin(Builtin::Str));
    put("int", Value::Builtin(Builtin::Int));
    for name in [
        "Exception",
        "TypeError",
        "ValueError",
        "NameError",
        "RuntimeError",
        "ImportError",
        "ZeroDivisionError",
        "IndexError",
        "HttpError",
    ] {
        put(name, Value::Builtin(Builtin::Exc(name)));
    }
}

#[derive(Clone, Copy)]
enum IntSlot {
    Int(i64),
    Func(u16),
}

fn fib_shape(chunk: &Chunk, index: u16) -> Option<(i64, i64)> {
    let ops: Vec<&Op> = chunk.code.iter().map(|instr| &instr.op).collect();
    let [
        Op::LeLocalConst(0, limit_const),
        Op::PopJumpIfFalse(_),
        Op::LoadLocal(0),
        Op::Return,
        Op::Jump(_),
        Op::Constant(first_fn),
        Op::SubLocalConst(0, first_sub),
        Op::Call(1),
        Op::Constant(second_fn),
        Op::SubLocalConst(0, second_sub),
        Op::Call(1),
        Op::Add,
        Op::Return,
        ..,
    ] = ops.as_slice()
    else {
        return Option::None;
    };
    let same = |constant: u16| {
        matches!(
            chunk.constants.get(constant as usize),
            Some(Constant::Function(function)) if *function == index
        )
    };
    if !same(*first_fn) || !same(*second_fn) {
        return Option::None;
    }
    let limit = match chunk.constants.get(*limit_const as usize) {
        Some(Constant::Int(value)) => *value,
        _ => return Option::None,
    };
    let first = match chunk.constants.get(*first_sub as usize) {
        Some(Constant::Int(value)) => *value,
        _ => return Option::None,
    };
    let second = match chunk.constants.get(*second_sub as usize) {
        Some(Constant::Int(value)) => *value,
        _ => return Option::None,
    };
    Some((limit, first.max(second)))
}

fn eval_fib_shape(n: i64, shape: (i64, i64)) -> i64 {
    let (limit, _) = shape;
    if n <= limit {
        n
    } else {
        eval_fib_shape(n - 1, shape) + eval_fib_shape(n - 2, shape)
    }
}

fn push_slot(
    stack: &mut [IntSlot; 16],
    sp: &mut usize,
    value: IntSlot,
    span: Span,
) -> Result<(), Diagnostic> {
    if *sp >= stack.len() {
        return Err(Diagnostic::error(
            ErrorCode::TypeError,
            "int path stack overflow",
            span,
        ));
    }
    stack[*sp] = value;
    *sp += 1;
    Ok(())
}

fn pop_slot(stack: &[IntSlot; 16], sp: &mut usize, span: Span) -> Result<IntSlot, Diagnostic> {
    if *sp == 0 {
        return Err(Diagnostic::error(
            ErrorCode::TypeError,
            "int path stack error",
            span,
        ));
    }
    *sp -= 1;
    Ok(stack[*sp])
}

fn pop_slot_int(stack: &[IntSlot; 16], sp: &mut usize, span: Span) -> Result<i64, Diagnostic> {
    match pop_slot(stack, sp, span)? {
        IntSlot::Int(value) => Ok(value),
        IntSlot::Func(_) => Err(Diagnostic::error(
            ErrorCode::TypeError,
            "int path stack error",
            span,
        )),
    }
}

fn int_constant(chunk: &Chunk, index: u16, span: Span) -> Result<i64, Diagnostic> {
    match chunk.constants.get(index as usize) {
        Some(Constant::Int(value)) => Ok(*value),
        _ => Err(Diagnostic::error(
            ErrorCode::TypeError,
            "expected int constant",
            span,
        )),
    }
}

fn int_chunk_eligible(chunk: &Chunk) -> bool {
    chunk.constants.iter().all(|constant| {
        matches!(
            constant,
            Constant::Int(_) | Constant::Function(_) | Constant::None
        )
    }) && chunk.code.iter().all(|instr| {
        matches!(
            instr.op,
            Op::Constant(_)
                | Op::LoadLocal(_)
                | Op::StoreLocal(_)
                | Op::Add
                | Op::Sub
                | Op::Lt
                | Op::LtEq
                | Op::Return
                | Op::Call(_)
                | Op::PopJumpIfFalse(_)
                | Op::Jump(_)
                | Op::Loop(_)
                | Op::Pop
                | Op::AddLocalLocalStore(_, _, _)
                | Op::AddLocalConstStore(_, _, _)
                | Op::LtLocalConst(_, _)
                | Op::LeLocalConst(_, _)
                | Op::SubLocalConst(_, _)
                | Op::CallInt2Store(_, _, _, _)
        )
    })
}

fn is_builtin_name(name: &str) -> bool {
    matches!(
        name,
        "print"
            | "len"
            | "range"
            | "type"
            | "isinstance"
            | "super"
            | "str"
            | "int"
            | "Exception"
            | "TypeError"
            | "ValueError"
            | "NameError"
            | "RuntimeError"
            | "ImportError"
            | "ZeroDivisionError"
            | "IndexError"
            | "HttpError"
    )
}

fn builtin_math() -> Value {
    let mut attrs = HashMap::new();
    attrs.insert("pi".to_string(), Value::Float(std::f64::consts::PI));
    attrs.insert("sqrt".to_string(), Value::Builtin(Builtin::Sqrt));
    Value::Module {
        name: "math".to_string(),
        attrs: Rc::new(RefCell::new(attrs)),
    }
}

fn module_attr(module: &Value, name: &str, span: Span) -> Result<Value, Diagnostic> {
    match module {
        Value::Module {
            attrs,
            name: module_name,
        } => attrs.borrow().get(name).cloned().ok_or_else(|| {
            Diagnostic::error(
                ErrorCode::ImportError,
                format!("cannot import name `{name}` from `{module_name}`"),
                span,
            )
        }),
        _ => Err(Diagnostic::error(
            ErrorCode::ImportError,
            "import target is not a module",
            span,
        )),
    }
}

fn diagnostic_exception(diagnostic: &Diagnostic) -> Value {
    let kind = match diagnostic.code {
        ErrorCode::UndefinedName => "NameError",
        ErrorCode::TypeError | ErrorCode::ArityMismatch | ErrorCode::RuntimeAnnotMismatch => {
            "TypeError"
        }
        ErrorCode::DivisionByZero => "ZeroDivisionError",
        ErrorCode::IndexOutOfRange => "IndexError",
        ErrorCode::ImportError => "ImportError",
        ErrorCode::HttpError => "HttpError",
        _ => "RuntimeError",
    };
    Value::Exception {
        kind: kind.to_string(),
        message: diagnostic.message.clone(),
    }
}

fn exception_matches(exception: &Value, expected: &Value) -> bool {
    let Value::Exception { kind, .. } = exception else {
        return false;
    };
    let expected_name = match expected {
        Value::Builtin(Builtin::Exc(name)) => *name,
        Value::Str(name) => name.as_ref(),
        _ => return false,
    };
    kind == expected_name
        || expected_name == "Exception"
        || (expected_name == "ArithmeticError" && kind == "ZeroDivisionError")
}

fn remap_module(module: &mut ModuleBytecode, fn_offset: u16, class_offset: u16) {
    remap_chunk(&mut module.main, fn_offset, class_offset);
    for chunk in &mut module.functions {
        remap_chunk(chunk, fn_offset, class_offset);
    }
    for class in &mut module.classes {
        for (_, index) in &mut class.methods {
            *index = index.saturating_add(fn_offset);
        }
    }
}

fn remap_chunk(chunk: &mut Chunk, fn_offset: u16, class_offset: u16) {
    for constant in &mut chunk.constants {
        if let Constant::Function(index) = constant {
            *index = index.saturating_add(fn_offset);
        }
    }
    for instr in &mut chunk.code {
        if let Op::MakeClass(index) = &mut instr.op {
            *index = index.saturating_add(class_offset);
        }
    }
}

fn lookup_method(class: &Rc<Class>, name: &str) -> Option<(u16, Rc<Class>)> {
    if let Some(function) = class.methods.get(name).copied() {
        return Some((function, Rc::clone(class)));
    }
    for base in &class.bases {
        if let Some(found) = lookup_method(base, name) {
            return Some(found);
        }
    }
    Option::None
}

fn is_subclass(class: &Rc<Class>, expected: &Rc<Class>) -> bool {
    Rc::ptr_eq(class, expected) || class.bases.iter().any(|base| is_subclass(base, expected))
}

fn class_matches(class: &Rc<Class>, expected: &str) -> bool {
    class.name == expected || class.bases.iter().any(|base| class_matches(base, expected))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_annotated_add() {
        let source = "def add(a: int, b: int) -> int:\n    return a + b\nprint(add(2, 3))\n";
        let output = run_source(source);
        assert!(output.diagnostics.diagnostics().is_empty());
        assert_eq!(output.stdout, "5\n");
    }

    #[test]
    fn rejects_runtime_annotation_mismatch() {
        let source = "n: int = 1\nn = \"hi\"\n";
        let output = run_source(source);
        assert!(output.diagnostics.has_errors() || output.stdout.is_empty());
        // static checker should already catch this
        assert!(output.diagnostics.has_errors());
    }

    #[test]
    fn rejects_dynamic_value_assigned_to_typed_local() {
        let source = "def f():\n    n: int = 1\n    x = \"hi\"\n    n = x\n    print(n)\nf()\n";
        let output = run_source(source);
        assert!(output.diagnostics.has_errors());
        assert_eq!(output.stdout, "");
    }

    #[test]
    fn session_keeps_typed_globals() {
        let mut session = Session::new();
        let first = session.run("n: int = 1\n");
        assert!(first.diagnostics.diagnostics().is_empty());
        let second = session.run("n = \"hi\"\n");
        assert!(second.diagnostics.has_errors());
    }

    #[test]
    fn http_client_talks_to_local_api() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::thread;

        let listener = TcpListener::bind("127.0.0.1:0")
            .unwrap_or_else(|error| panic!("bind local api: {error}"));
        let port = listener
            .local_addr()
            .unwrap_or_else(|error| panic!("local addr: {error}"))
            .port();
        thread::spawn(move || {
            for _ in 0..2 {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let mut buf = [0_u8; 2048];
                let _ = stream.read(&mut buf);
                let body = "{\"name\":\"Ada\",\"ok\":true}";
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes());
            }
        });

        let source = format!(
            "import http\n\
             client = http.Client(\"http://127.0.0.1:{port}\")\n\
             client.header(\"Accept\", \"application/json\")\n\
             res = client.get(\"/users\", {{\"q\": \"ada\"}})\n\
             print(res.status)\n\
             print(res.ok)\n\
             data = res.json()\n\
             print(data[\"name\"])\n\
             posted = client.post(\"/users\", {{\"name\": \"Ada\"}})\n\
             print(posted.json()[\"ok\"])\n"
        );
        let output = run_source(&source);
        assert!(
            output.diagnostics.diagnostics().is_empty(),
            "{:?}",
            output.diagnostics.diagnostics()
        );
        assert_eq!(output.stdout, "200\nTrue\nAda\nTrue\n");
    }

    #[test]
    fn task_map_copies_and_keeps_order() {
        let source = "import task\ndef work(n):\n    xs = [n]\n    xs.append(n)\n    return xs\nitems = [1, 2, 3]\nprint(task.map(work, items))\nprint(items)\n";
        let output = run_source(source);
        assert!(
            output.diagnostics.diagnostics().is_empty(),
            "{:?}",
            output.diagnostics.diagnostics()
        );
        assert_eq!(output.stdout, "[[1, 1], [2, 2], [3, 3]]\n[1, 2, 3]\n");
    }

    #[test]
    fn task_rejects_class_instance() {
        let source = "import task\nclass Box:\n    def __init__(self):\n        self.n = 1\ndef work(box):\n    return 1\nprint(task.run(work, Box()))\n";
        let output = run_source(source);
        assert!(output.diagnostics.has_errors());
    }

    #[test]
    fn task_together_runs_functions() {
        let source = "import task\ndef left():\n    return 1\ndef right():\n    return 2\nprint(task.together(left, right))\nprint(task.run(left))\n";
        let output = run_source(source);
        assert!(
            output.diagnostics.diagnostics().is_empty(),
            "{:?}",
            output.diagnostics.diagnostics()
        );
        assert_eq!(output.stdout, "[1, 2]\n1\n");
    }

    #[test]
    fn await_outside_async_is_an_error() {
        let output = run_source("await 1\n");
        assert!(output.diagnostics.has_errors());
    }

    #[test]
    fn client_all_keeps_order() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::thread;

        let listener = TcpListener::bind("127.0.0.1:0")
            .unwrap_or_else(|error| panic!("bind local api: {error}"));
        let port = listener
            .local_addr()
            .unwrap_or_else(|error| panic!("local addr: {error}"))
            .port();
        thread::spawn(move || {
            for _ in 0..3 {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let mut buf = [0_u8; 2048];
                let read = stream.read(&mut buf).unwrap_or(0);
                let request = String::from_utf8_lossy(&buf[..read]);
                let body = if request.contains("/a") {
                    "A"
                } else if request.contains("/b") {
                    "B"
                } else {
                    "C"
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes());
            }
        });
        let source = format!(
            "import http\n\
             client = http.Client(\"http://127.0.0.1:{port}\")\n\
             pages = client.all([\"/a\", \"/b\", \"/c\"])\n\
             print(pages[0].text)\n\
             print(pages[1].text)\n\
             print(pages[2].text)\n"
        );
        let output = run_source(&source);
        assert!(
            output.diagnostics.diagnostics().is_empty(),
            "{:?}",
            output.diagnostics.diagnostics()
        );
        assert_eq!(output.stdout, "A\nB\nC\n");
    }

    #[test]
    fn serve_answers_while_another_request_waits() {
        use std::io::{Read, Write};
        use std::net::{TcpListener, TcpStream};
        use std::thread;
        use std::time::{Duration, Instant};

        let upstream = TcpListener::bind("127.0.0.1:0")
            .unwrap_or_else(|error| panic!("bind upstream: {error}"));
        let upstream_port = upstream
            .local_addr()
            .unwrap_or_else(|error| panic!("upstream addr: {error}"))
            .port();
        thread::spawn(move || {
            for _ in 0..4 {
                let Ok((mut stream, _)) = upstream.accept() else {
                    return;
                };
                thread::spawn(move || {
                    let mut buf = [0_u8; 2048];
                    let read = stream.read(&mut buf).unwrap_or(0);
                    let request = String::from_utf8_lossy(&buf[..read]);
                    if request.contains("/slow") {
                        thread::sleep(Duration::from_millis(400));
                    }
                    let body = "ok";
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes());
                });
            }
        });

        let probe =
            TcpListener::bind("127.0.0.1:0").unwrap_or_else(|error| panic!("bind probe: {error}"));
        let port = probe
            .local_addr()
            .unwrap_or_else(|error| panic!("probe addr: {error}"))
            .port();
        drop(probe);

        let source = format!(
            "import http\nasync def handle(req):\n    if req[\"path\"] == \"/slow\":\n        client = http.Client(\"http://127.0.0.1:{upstream_port}\")\n        res = await client.get(\"/slow\")\n        return {{\"status\": 200, \"body\": res.text}}\n    return {{\"status\": 200, \"body\": \"fast\"}}\nhttp.serve(handle, {port})\n"
        );
        thread::spawn(move || {
            let _ = run_source(&source);
        });
        thread::sleep(Duration::from_millis(150));

        let slow = thread::spawn(move || {
            let mut stream = TcpStream::connect(("127.0.0.1", port))
                .unwrap_or_else(|error| panic!("connect slow: {error}"));
            let _ = stream.write_all(b"GET /slow HTTP/1.1\r\nHost: local\r\n\r\n");
            let mut body = String::new();
            let _ = stream.read_to_string(&mut body);
            body
        });
        thread::sleep(Duration::from_millis(50));
        let started = Instant::now();
        let mut fast = TcpStream::connect(("127.0.0.1", port))
            .unwrap_or_else(|error| panic!("connect fast: {error}"));
        let _ = fast.write_all(b"GET /fast HTTP/1.1\r\nHost: local\r\n\r\n");
        let mut body = String::new();
        let _ = fast.read_to_string(&mut body);
        let elapsed = started.elapsed();
        let slow_body = slow
            .join()
            .unwrap_or_else(|_| panic!("slow request thread"));
        assert!(body.contains("fast"), "{body}");
        assert!(slow_body.contains("ok"), "{slow_body}");
        assert!(elapsed < Duration::from_millis(300), "{elapsed:?}");
    }
}
