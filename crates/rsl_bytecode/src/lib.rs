//! Bytecode representation and disassembler.

use rsl_diagnostics::Span;

/// Runtime type tag used by casts and annotated signatures.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TypeTag {
    /// Integer.
    Int,
    /// Float.
    Float,
    /// String.
    Str,
    /// Boolean.
    Bool,
    /// None.
    None,
    /// List.
    List,
    /// Dict.
    Dict,
    /// Instance of a class.
    Class(String),
}

impl TypeTag {
    /// Parses a builtin type name.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "int" => Self::Int,
            "float" => Self::Float,
            "str" => Self::Str,
            "bool" => Self::Bool,
            "None" => Self::None,
            "list" => Self::List,
            "dict" => Self::Dict,
            _ => return Option::None,
        })
    }

    /// Display name.
    #[must_use]
    pub fn name(&self) -> &str {
        match self {
            Self::Int => "int",
            Self::Float => "float",
            Self::Str => "str",
            Self::Bool => "bool",
            Self::None => "None",
            Self::List => "list",
            Self::Dict => "dict",
            Self::Class(name) => name,
        }
    }
}

/// Constant pool entry.
#[derive(Clone, Debug, PartialEq)]
pub enum Constant {
    /// Integer.
    Int(i64),
    /// Float.
    Float(f64),
    /// String.
    String(String),
    /// Boolean.
    Bool(bool),
    /// None.
    None,
    /// Nested function index.
    Function(u16),
}

/// Bytecode instruction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    /// Push a constant.
    Constant(u16),
    /// Load a local slot.
    LoadLocal(u16),
    /// Store a local slot.
    StoreLocal(u16),
    /// Load a global name.
    LoadGlobal(u16),
    /// Store a global name.
    StoreGlobal(u16),
    /// Check that the top of stack matches a type.
    Cast(TypeTag),
    /// Discard the top of stack.
    Pop,
    /// Unary plus.
    Plus,
    /// Unary minus.
    Neg,
    /// Logical not.
    Not,
    /// Addition.
    Add,
    /// Subtraction.
    Sub,
    /// Multiplication.
    Mul,
    /// Division.
    Div,
    /// Floor division.
    FloorDiv,
    /// Modulo.
    Mod,
    /// Equality.
    Eq,
    /// Inequality.
    NotEq,
    /// Less than.
    Lt,
    /// Less or equal.
    LtEq,
    /// Greater than.
    Gt,
    /// Greater or equal.
    GtEq,
    /// Jump forward by offset.
    Jump(u16),
    /// Jump forward if the top is falsy, keeping the value.
    JumpIfFalse(u16),
    /// Jump forward if the top is truthy, keeping the value.
    JumpIfTrue(u16),
    /// Pop and jump forward if falsy.
    PopJumpIfFalse(u16),
    /// Absolute loop jump.
    Loop(u16),
    /// Call a function with argc arguments.
    Call(u8),
    /// Return from the current function.
    Return,
    /// Build a list from N stack values.
    MakeList(u16),
    /// Index a value.
    Index,
    /// Load an attribute.
    GetAttr(u16),
    /// Convert the top value into an iterator.
    GetIter,
    /// Advance an iterator or jump to end.
    ForIter(u16),
    /// Build a dict from N key/value pairs.
    MakeDict(u16),
    /// Store an attribute.
    SetAttr(u16),
    /// Store an index.
    SetIndex,
    /// Membership test.
    Contains,
    /// Create a class object from a descriptor.
    MakeClass(u16),
    /// Store a name as a constant.
    StoreConst(u16),
    /// Store a local constant.
    StoreConstLocal(u16),
    /// Push an exception handler. Offsets are relative to the next instruction.
    PushHandler(u16),
    /// Pop the current exception handler.
    PopHandler,
    /// Raise the exception on the stack.
    Raise,
    /// Import a module and push it.
    Import(u16),
    /// Import a name from a module and push it.
    ImportFrom(u16, u16),
    /// Duplicate the top of stack.
    Dup,
    /// Test whether the exception matches a type.
    MatchExcept,
    /// `locals[dst] = locals[left] + locals[right]` for integers.
    AddLocalLocalStore(u16, u16, u16),
    /// `locals[dst] = locals[src] + const`.
    AddLocalConstStore(u16, u16, u16),
    /// Push `locals[slot] < const`.
    LtLocalConst(u16, u16),
    /// Push `locals[slot] <= const`.
    LeLocalConst(u16, u16),
    /// Push `locals[slot] - const`.
    SubLocalConst(u16, u16),
    /// `locals[dst] = function(locals[left], locals[right])` for an int function.
    CallInt2Store(u16, u16, u16, u16),
    /// Wait for a pending HTTP operation.
    Await,
}

/// One instruction plus its source span.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Instr {
    /// Opcode.
    pub op: Op,
    /// Source span.
    pub span: Span,
}

/// Compiled function or module body.
#[derive(Clone, Debug, PartialEq)]
pub struct Chunk {
    /// Function or module name.
    pub name: String,
    /// Instructions.
    pub code: Vec<Instr>,
    /// Constants.
    pub constants: Vec<Constant>,
    /// Names used by global and attribute ops.
    pub names: Vec<String>,
    /// Local slot names.
    pub locals: Vec<String>,
    /// Parameter count.
    pub arity: u8,
    /// Optional parameter type tags, aligned with locals.
    pub param_types: Vec<Option<TypeTag>>,
    /// Optional return type.
    pub return_type: Option<TypeTag>,
    /// `async def` function.
    pub is_async: bool,
}

impl Chunk {
    /// Creates an empty chunk.
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            code: Vec::new(),
            constants: Vec::new(),
            names: Vec::new(),
            locals: Vec::new(),
            arity: 0,
            param_types: Vec::new(),
            return_type: Option::None,
            is_async: false,
        }
    }

    /// Adds a constant and returns its index.
    pub fn add_constant(&mut self, constant: Constant) -> u16 {
        if let Some(index) = self
            .constants
            .iter()
            .position(|existing| existing == &constant)
        {
            return u16::try_from(index).unwrap_or(u16::MAX);
        }
        let index = self.constants.len();
        self.constants.push(constant);
        u16::try_from(index).unwrap_or(u16::MAX)
    }

    /// Adds a name and returns its index.
    pub fn add_name(&mut self, name: impl Into<String>) -> u16 {
        let name = name.into();
        if let Some(index) = self.names.iter().position(|existing| existing == &name) {
            return u16::try_from(index).unwrap_or(u16::MAX);
        }
        let index = self.names.len();
        self.names.push(name);
        u16::try_from(index).unwrap_or(u16::MAX)
    }

    /// Emits an instruction.
    pub fn emit(&mut self, op: Op, span: Span) {
        self.code.push(Instr { op, span });
    }
}

/// Compiled class descriptor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClassDesc {
    /// Class name.
    pub name: String,
    /// Base class names.
    pub bases: Vec<String>,
    /// Method names and function indices.
    pub methods: Vec<(String, u16)>,
}

/// Compiled module.
#[derive(Clone, Debug, PartialEq)]
pub struct ModuleBytecode {
    /// Top-level chunk.
    pub main: Chunk,
    /// Nested functions.
    pub functions: Vec<Chunk>,
    /// Class descriptors.
    pub classes: Vec<ClassDesc>,
    /// Public global names and stored type names.
    pub exports: Vec<(String, String)>,
}

/// Disassembles a module.
#[must_use]
pub fn disassemble_module(module: &ModuleBytecode) -> String {
    let mut out = disassemble_chunk(&module.main);
    for function in &module.functions {
        out.push('\n');
        out.push_str(&disassemble_chunk(function));
    }
    out
}

/// Disassembles one chunk.
#[must_use]
pub fn disassemble_chunk(chunk: &Chunk) -> String {
    let mut out = format!("== {} ==\n", chunk.name);
    for (offset, instr) in chunk.code.iter().enumerate() {
        let _ = std::fmt::Write::write_fmt(
            &mut out,
            format_args!("{offset:04} {}\n", format_op(chunk, &instr.op)),
        );
    }
    out
}

fn format_op(chunk: &Chunk, op: &Op) -> String {
    match op {
        Op::Constant(index) => format!("CONSTANT {index} ({})", format_const(chunk, *index)),
        Op::LoadLocal(slot) => format!("LOAD_LOCAL {slot} ({})", local_name(chunk, *slot)),
        Op::StoreLocal(slot) => format!("STORE_LOCAL {slot} ({})", local_name(chunk, *slot)),
        Op::LoadGlobal(index) => format!("LOAD_GLOBAL {index} ({})", name_at(chunk, *index)),
        Op::StoreGlobal(index) => format!("STORE_GLOBAL {index} ({})", name_at(chunk, *index)),
        Op::Cast(tag) => format!("CAST {}", tag.name()),
        Op::Pop => "POP".to_string(),
        Op::Plus => "PLUS".to_string(),
        Op::Neg => "NEG".to_string(),
        Op::Not => "NOT".to_string(),
        Op::Add => "ADD".to_string(),
        Op::Sub => "SUB".to_string(),
        Op::Mul => "MUL".to_string(),
        Op::Div => "DIV".to_string(),
        Op::FloorDiv => "FLOOR_DIV".to_string(),
        Op::Mod => "MOD".to_string(),
        Op::Eq => "EQ".to_string(),
        Op::NotEq => "NOT_EQ".to_string(),
        Op::Lt => "LT".to_string(),
        Op::LtEq => "LT_EQ".to_string(),
        Op::Gt => "GT".to_string(),
        Op::GtEq => "GT_EQ".to_string(),
        Op::Jump(offset) => format!("JUMP {offset}"),
        Op::JumpIfFalse(offset) => format!("JUMP_IF_FALSE {offset}"),
        Op::JumpIfTrue(offset) => format!("JUMP_IF_TRUE {offset}"),
        Op::PopJumpIfFalse(offset) => format!("POP_JUMP_IF_FALSE {offset}"),
        Op::Loop(target) => format!("LOOP {target}"),
        Op::Call(argc) => format!("CALL {argc}"),
        Op::Return => "RETURN".to_string(),
        Op::MakeList(count) => format!("MAKE_LIST {count}"),
        Op::Index => "INDEX".to_string(),
        Op::GetAttr(index) => format!("GET_ATTR {index} ({})", name_at(chunk, *index)),
        Op::GetIter => "GET_ITER".to_string(),
        Op::ForIter(offset) => format!("FOR_ITER {offset}"),
        Op::MakeDict(count) => format!("MAKE_DICT {count}"),
        Op::SetAttr(index) => format!("SET_ATTR {index} ({})", name_at(chunk, *index)),
        Op::SetIndex => "SET_INDEX".to_string(),
        Op::Contains => "CONTAINS".to_string(),
        Op::MakeClass(index) => format!("MAKE_CLASS {index}"),
        Op::StoreConst(index) => format!("STORE_CONST {index} ({})", name_at(chunk, *index)),
        Op::StoreConstLocal(slot) => {
            format!("STORE_CONST_LOCAL {slot} ({})", local_name(chunk, *slot))
        }
        Op::PushHandler(offset) => format!("PUSH_HANDLER {offset}"),
        Op::PopHandler => "POP_HANDLER".to_string(),
        Op::Raise => "RAISE".to_string(),
        Op::Import(index) => format!("IMPORT {index} ({})", name_at(chunk, *index)),
        Op::ImportFrom(module, name) => format!(
            "IMPORT_FROM {} ({}) . {} ({})",
            module,
            name_at(chunk, *module),
            name,
            name_at(chunk, *name)
        ),
        Op::Dup => "DUP".to_string(),
        Op::MatchExcept => "MATCH_EXCEPT".to_string(),
        Op::AddLocalLocalStore(dst, left, right) => {
            format!("ADD_LOCAL_LOCAL_STORE {dst} {left} {right}")
        }
        Op::AddLocalConstStore(dst, src, constant) => {
            format!("ADD_LOCAL_CONST_STORE {dst} {src} {constant}")
        }
        Op::LtLocalConst(slot, constant) => format!("LT_LOCAL_CONST {slot} {constant}"),
        Op::LeLocalConst(slot, constant) => format!("LE_LOCAL_CONST {slot} {constant}"),
        Op::SubLocalConst(slot, constant) => format!("SUB_LOCAL_CONST {slot} {constant}"),
        Op::CallInt2Store(dst, function, left, right) => {
            format!("CALL_INT2_STORE {dst} {function} {left} {right}")
        }
        Op::Await => "AWAIT".to_string(),
    }
}

fn format_const(chunk: &Chunk, index: u16) -> String {
    match chunk.constants.get(index as usize) {
        Some(Constant::Int(value)) => value.to_string(),
        Some(Constant::Float(value)) => value.to_string(),
        Some(Constant::String(value)) => format!("\"{value}\""),
        Some(Constant::Bool(value)) => value.to_string(),
        Some(Constant::None) => "None".to_string(),
        Some(Constant::Function(index)) => format!("<fn {index}>"),
        Option::None => "<invalid>".to_string(),
    }
}

fn name_at(chunk: &Chunk, index: u16) -> &str {
    chunk
        .names
        .get(index as usize)
        .map_or("<invalid>", String::as_str)
}

fn local_name(chunk: &Chunk, slot: u16) -> &str {
    chunk
        .locals
        .get(slot as usize)
        .map_or("<invalid>", String::as_str)
}
