//! Typed AST to register bytecode compiler.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use rsl_ast::{
    Arg, BinaryOp, ClassDef, Clause, ComprehensionKind, ExceptHandler, Expr, ExprKind, FormatPart,
    FunctionDef, LogicalOp, Module, Param, ParamKind, Stmt, StmtKind, UnaryOp,
};
use rsl_bytecode::{Capture, Chunk, Constant, Handled, NO_NAME, Op, ParamInfo, Reg};
use rsl_diagnostics::{Diagnostic, DiagnosticBag, ErrorCode, SourceFile, Span};
use rsl_parser::parse;
use rsl_types::{Type, TypeEnv, TypedModule, check_module_in, declared_types, import_binding};

mod names;

use names::{bindings, captured, captured_by_expr};

/// Registers one function may use.
const MAX_REGISTERS: u16 = 60_000;
/// Elements of a literal built from registers at once.
const LITERAL_CHUNK: usize = 64;

/// How module-level names are stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Names that no function uses live in registers until the module ends.
    Script,
    /// Every name is global and expression results are printed.
    Interactive,
    /// Every name is global at once, because modules may import each other while they run.
    Module,
    /// Like `Module`, and a failed `assert` reports the values that it used.
    Test,
}

/// Compiler output.
#[derive(Clone, Debug)]
pub struct CompileOutput {
    /// Compiled module body, if compilation succeeded.
    pub module: Option<Arc<Chunk>>,
    /// Diagnostics from parse, type check, or compile.
    pub diagnostics: DiagnosticBag,
    /// Names, signatures, and classes after a successful check.
    pub env: TypeEnv,
}

/// Parses, checks, and compiles a standalone source text.
#[must_use]
pub fn compile_source(source: &str) -> CompileOutput {
    compile_source_in(
        &Arc::new(SourceFile::new("<string>", source)),
        &TypeEnv::default(),
        Mode::Script,
    )
}

/// Parses, checks, and compiles source against a persistent type environment.
#[must_use]
pub fn compile_source_in(source: &Arc<SourceFile>, env: &TypeEnv, mode: Mode) -> CompileOutput {
    let parsed = parse(&source.source);
    let mut output = CompileOutput {
        module: None,
        diagnostics: parsed.diagnostics,
        env: env.clone(),
    };
    if output.diagnostics.has_errors() {
        return output;
    }
    let typed = check_module_in(&parsed.module, env);
    for diagnostic in typed.diagnostics.diagnostics() {
        output.diagnostics.push(diagnostic.clone());
    }
    if output.diagnostics.has_errors() {
        return output;
    }
    let mut compiler = Compiler {
        typed: &typed,
        source,
        mode,
        scopes: Vec::new(),
    };
    match compiler.module(&parsed.module) {
        Ok(chunk) => {
            output.module = Some(Arc::new(chunk));
            output.env = typed.env;
        }
        Err(diagnostic) => output.diagnostics.push(diagnostic),
    }
    output
}

type Result<T> = std::result::Result<T, Diagnostic>;

/// Where a name lives.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Place {
    Register(Reg),
    Cell(Reg),
    Free(u16),
    Global,
}

/// Names that exist only in part of a function: comprehension variables and class members.
struct Overlay {
    names: HashMap<String, Place>,
    is_class: bool,
}

/// Work that leaving a region early must do.
#[derive(Clone)]
enum Block<'a> {
    Loop {
        start: usize,
        breaks: Vec<usize>,
    },
    Handler,
    Finally(&'a [Stmt]),
    /// Context manager, and whether it is `async with`.
    With(Reg, bool),
}

struct Scope<'a> {
    chunk: Chunk,
    is_module: bool,
    places: HashMap<String, Place>,
    overlays: Vec<Overlay>,
    globals: HashSet<String>,
    nonlocals: HashSet<String>,
    /// Names that nested functions capture.
    captured: HashSet<String>,
    free: HashMap<String, u16>,
    /// Declared types of local names.
    declared: HashMap<String, Type>,
    /// Names known to be set at this point.
    assigned: HashSet<String>,
    blocks: Vec<Block<'a>>,
    /// Registers of exceptions being handled, innermost last.
    handled: Vec<Reg>,
    return_type: Type,
    next: Reg,
    constants: HashMap<String, u16>,
    names: HashMap<String, u16>,
    /// Set when a limit of the bytecode format was exceeded.
    overflow: bool,
}

impl Scope<'_> {
    fn new(name: &str, source: &Arc<SourceFile>, is_module: bool) -> Self {
        Self {
            chunk: Chunk::new(name, Arc::clone(source)),
            is_module,
            places: HashMap::new(),
            overlays: Vec::new(),
            globals: HashSet::new(),
            nonlocals: HashSet::new(),
            captured: HashSet::new(),
            free: HashMap::new(),
            declared: HashMap::new(),
            assigned: HashSet::new(),
            blocks: Vec::new(),
            handled: Vec::new(),
            return_type: Type::Any,
            next: 0,
            constants: HashMap::new(),
            names: HashMap::new(),
            overflow: false,
        }
    }

    fn index(&mut self, index: usize) -> u16 {
        u16::try_from(index)
            .ok()
            .filter(|index| *index != NO_NAME)
            .unwrap_or_else(|| {
                self.overflow = true;
                0
            })
    }

    fn alloc(&mut self) -> Reg {
        let reg = self.next;
        if reg >= MAX_REGISTERS {
            self.overflow = true;
            return reg;
        }
        self.next += 1;
        self.chunk.registers = self.chunk.registers.max(self.next);
        reg
    }

    fn constant(&mut self, constant: Constant) -> u16 {
        // The debug form keeps `1`, `1.0`, `True`, and `"1"` apart.
        let key = format!("{constant:?}");
        if let Some(index) = self.constants.get(&key) {
            return *index;
        }
        let index = self.index(self.chunk.constants.len());
        self.chunk.constants.push(constant);
        self.constants.insert(key, index);
        index
    }

    fn name(&mut self, name: &str) -> u16 {
        if let Some(index) = self.names.get(name) {
            return *index;
        }
        let index = self.index(self.chunk.names.len());
        self.chunk.names.push(name.to_string());
        self.names.insert(name.to_string(), index);
        index
    }

    fn emit(&mut self, op: Op, span: Span) -> usize {
        self.chunk.code.push(op);
        self.chunk.spans.push(span);
        self.chunk.code.len() - 1
    }

    const fn here(&self) -> usize {
        self.chunk.code.len()
    }

    /// Records that the code since `start` handles the exception in a register.
    fn mark_handled(&mut self, start: usize, register: Reg) {
        let index = |index: usize| u32::try_from(index).unwrap_or(u32::MAX);
        let (start, end) = (index(start), index(self.here()));
        self.chunk.handled.push(Handled {
            start,
            end,
            register,
        });
    }

    /// Points the jumps at the next instruction.
    fn patch(&mut self, jumps: &[usize]) {
        let here = self.here();
        self.patch_to(jumps, here);
    }

    fn patch_to(&mut self, jumps: &[usize], target: usize) {
        let target = u32::try_from(target).unwrap_or(u32::MAX);
        for jump in jumps {
            let op = &mut self.chunk.code[*jump];
            *op = match *op {
                Op::JumpIfFalse(reg, _) => Op::JumpIfFalse(reg, target),
                Op::JumpIfTrue(reg, _) => Op::JumpIfTrue(reg, target),
                Op::PushHandler(reg, _) => Op::PushHandler(reg, target),
                _ => Op::Jump(target),
            };
        }
    }
}

struct Compiler<'a> {
    typed: &'a TypedModule,
    source: &'a Arc<SourceFile>,
    mode: Mode,
    scopes: Vec<Scope<'a>>,
}

impl<'a> Compiler<'a> {
    /// The scope being compiled. `scopes` is never empty while compiling.
    fn scope(&mut self) -> &mut Scope<'a> {
        let last = self.scopes.len() - 1;
        &mut self.scopes[last]
    }

    fn emit(&mut self, op: Op, span: Span) -> usize {
        self.scope().emit(op, span)
    }

    fn alloc(&mut self) -> Reg {
        self.scope().alloc()
    }

    fn module(&mut self, module: &'a Module) -> Result<Chunk> {
        let mut scope = Scope::new("<module>", self.source, true);
        scope.captured = captured(&module.body);
        for (name, binding) in &self.typed.env.globals {
            if binding.annotated {
                scope.declared.insert(name.clone(), binding.ty.clone());
            }
        }
        let mut kept = Vec::new();
        if self.mode == Mode::Script {
            for name in bindings(&module.body).locals {
                // A builtin name may fall back to the builtin when the binding did not run.
                if scope.captured.contains(&name) || is_builtin(&name) {
                    continue;
                }
                let reg = scope.alloc();
                scope.places.insert(name.clone(), Place::Register(reg));
                kept.push((name, reg));
            }
        }
        scope.chunk.locals = scope.next;
        self.scopes.push(scope);
        self.body(&module.body)?;
        let end = Span::point(module.span.end);
        for (name, reg) in kept {
            let index = self.scope().name(&name);
            self.emit(Op::StoreGlobal(reg, u32::from(index)), end);
        }
        self.emit(Op::ReturnNone, end);
        self.finish_scope(module.span)
    }

    fn finish_scope(&mut self, span: Span) -> Result<Chunk> {
        match self.scopes.pop() {
            Some(scope) if !scope.overflow => Ok(scope.chunk),
            _ => Err(error("this function is too large to compile", span)),
        }
    }

    // Names ------------------------------------------------------------------------------------

    fn resolve(&mut self, name: &str) -> Place {
        let scope = self.scope();
        if let Some(place) = scope
            .overlays
            .iter()
            .rev()
            .find_map(|overlay| overlay.names.get(name))
        {
            return *place;
        }
        if scope.globals.contains(name) {
            return Place::Global;
        }
        if let Some(place) = scope.places.get(name) {
            return *place;
        }
        let level = self.scopes.len() - 1;
        self.capture(level, name).map_or(Place::Global, Place::Free)
    }

    /// Finds `name` in the functions around `level` and threads its cell inwards.
    fn capture(&mut self, level: usize, name: &str) -> Option<u16> {
        if level == 0 {
            return None;
        }
        if let Some(index) = self.scopes[level].free.get(name) {
            return Some(*index);
        }
        let parent = &self.scopes[level - 1];
        let overlay = parent
            .overlays
            .iter()
            .rev()
            .filter(|overlay| !overlay.is_class)
            .find_map(|overlay| overlay.names.get(name));
        let place = if parent.globals.contains(name) {
            return None;
        } else {
            overlay.or_else(|| parent.places.get(name)).copied()
        };
        let capture = match place {
            Some(Place::Cell(reg)) => Capture::Local(reg),
            Some(_) => return None,
            None => Capture::Free(self.capture(level - 1, name)?),
        };
        let scope = &mut self.scopes[level];
        let index = scope.index(scope.chunk.captures.len());
        scope.chunk.captures.push(capture);
        scope.free.insert(name.to_string(), index);
        Some(index)
    }

    /// Declared type that a store to `name` must respect.
    fn declared(&mut self, name: &str) -> Option<Type> {
        let scope = self.scope();
        if scope.overlays.iter().any(|it| it.names.contains_key(name)) {
            return None;
        }
        if scope.globals.contains(name) {
            return self.scopes[0].declared.get(name).cloned();
        }
        if !scope.nonlocals.contains(name) {
            return scope.declared.get(name).cloned();
        }
        self.scopes
            .iter()
            .rev()
            .skip(1)
            .find(|scope| scope.places.contains_key(name))
            .and_then(|scope| scope.declared.get(name).cloned())
    }

    fn load_name(&mut self, name: &str, dst: Reg, span: Span) {
        match self.resolve(name) {
            Place::Register(reg) => {
                self.check_assigned(name, reg, span);
                if reg != dst {
                    self.emit(Op::Move(dst, reg), span);
                }
            }
            Place::Cell(reg) => {
                self.emit(Op::LoadCell(dst, reg), span);
            }
            Place::Free(index) => {
                self.emit(Op::LoadFree(dst, index), span);
            }
            Place::Global => {
                let index = self.scope().name(name);
                self.emit(Op::LoadGlobal(dst, u32::from(index)), span);
            }
        }
    }

    fn check_assigned(&mut self, name: &str, reg: Reg, span: Span) {
        let scope = self.scope();
        let overlay = scope.overlays.iter().any(|it| it.names.contains_key(name));
        if !overlay && !scope.assigned.contains(name) {
            let index = scope.name(name);
            scope.emit(Op::CheckLocal(reg, index), span);
            scope.assigned.insert(name.to_string());
        }
    }

    /// Stores a register, checking the declared type unless `value` proves it.
    fn store_name(&mut self, name: &str, mut src: Reg, value: Option<Span>, span: Span) {
        if let Some(ty) = self.declared(name)
            && value.is_none_or(|value| self.typed.needs_cast(&ty, value))
        {
            let checked = self.alloc();
            self.emit(Op::Move(checked, src), span);
            self.cast(checked, &ty, span);
            src = checked;
        }
        match self.resolve(name) {
            Place::Register(reg) => {
                if reg != src {
                    self.emit(Op::Move(reg, src), span);
                }
            }
            Place::Cell(reg) => {
                self.emit(Op::StoreCell(reg, src), span);
            }
            Place::Free(index) => {
                self.emit(Op::StoreFree(index, src), span);
            }
            Place::Global => {
                let index = self.scope().name(name);
                self.emit(Op::StoreGlobal(src, u32::from(index)), span);
            }
        }
        self.scope().assigned.insert(name.to_string());
    }

    fn cast(&mut self, reg: Reg, ty: &Type, span: Span) {
        let index = self.type_index(ty);
        self.emit(Op::Cast(reg, index), span);
    }

    fn type_index(&mut self, ty: &Type) -> u16 {
        let scope = self.scope();
        let position = scope.chunk.types.iter().position(|known| known == ty);
        let index = position.unwrap_or_else(|| {
            scope.chunk.types.push(ty.clone());
            scope.chunk.types.len() - 1
        });
        scope.index(index)
    }

    // Statements -------------------------------------------------------------------------------

    fn body(&mut self, body: &'a [Stmt]) -> Result<()> {
        for stmt in body {
            let mark = self.scope().next;
            self.stmt(stmt)?;
            self.scope().next = mark;
        }
        Ok(())
    }

    /// Compiles a body that may not run, and returns the names it certainly sets.
    ///
    /// `None` means that control never leaves the body through its end.
    fn branch(&mut self, body: &'a [Stmt]) -> Result<Option<HashSet<String>>> {
        let before = self.scope().assigned.clone();
        self.body(body)?;
        let after = std::mem::replace(&mut self.scope().assigned, before);
        let leaves = body.last().is_some_and(|stmt| {
            matches!(
                stmt.kind,
                StmtKind::Return(_) | StmtKind::Raise(_) | StmtKind::Break | StmtKind::Continue
            )
        });
        Ok((!leaves).then_some(after))
    }

    /// Keeps the names that every branch sets.
    fn merge(&mut self, branches: impl IntoIterator<Item = Option<HashSet<String>>>) {
        let merged = branches
            .into_iter()
            .flatten()
            .reduce(|left, right| left.intersection(&right).cloned().collect());
        if let Some(merged) = merged {
            self.scope().assigned = merged;
        }
    }

    fn stmt(&mut self, stmt: &'a Stmt) -> Result<()> {
        let span = stmt.span;
        match &stmt.kind {
            StmtKind::Expr(expr) => {
                let echo = self.mode == Mode::Interactive && self.scope().is_module;
                if !echo && matches!(expr.kind, ExprKind::String(_)) {
                    return Ok(());
                }
                let reg = self.expr(expr)?;
                if echo {
                    self.emit(Op::Echo(reg), span);
                }
                if matches!(expr.kind, ExprKind::Call { .. }) && self.scope().chunk.is_async {
                    self.emit(Op::CheckAwaited(reg), span);
                }
            }
            StmtKind::Assign { name, value, .. } | StmtKind::Const { name, value, .. } => {
                self.assign(name, value, span)?;
            }
            StmtKind::Unpack { targets, value } => self.unpack(targets, value, span)?,
            StmtKind::AugAssign { target, op, value } => {
                self.aug_assign(target, *op, value, span)?;
            }
            StmtKind::AssignAttr {
                target,
                name,
                value,
                ..
            } => {
                let target = self.expr(target)?;
                let value = self.expr(value)?;
                let name = self.scope().name(name);
                self.emit(Op::SetAttr(target, name, value), span);
            }
            StmtKind::AssignIndex {
                target,
                index,
                value,
            } => {
                let (index_span, value_span) = (index.span, value.span);
                let target = self.expr(target)?;
                let index = self.expr(index)?;
                self.check_element(index_span, index);
                let value = self.expr(value)?;
                self.check_element(value_span, value);
                self.emit(Op::SetIndex(target, index, value), span);
            }
            StmtKind::Delete(targets) => {
                for target in targets {
                    match &target.kind {
                        ExprKind::Index { target, index } => {
                            let target = self.expr(target)?;
                            let index = self.expr(index)?;
                            self.emit(Op::DelIndex(target, index), span);
                        }
                        ExprKind::Attr { target, name } => {
                            let target = self.expr(target)?;
                            let name = self.scope().name(name);
                            self.emit(Op::DelAttr(target, name), span);
                        }
                        _ => return Err(error("cannot delete this expression", target.span)),
                    }
                }
            }
            StmtKind::Assert { condition, message } if self.mode == Mode::Test => {
                self.assert_shown(condition, message.as_ref(), span)?;
            }
            StmtKind::Assert { condition, message } => {
                let passed = self.jump_if(condition, true)?;
                let reg = self.alloc();
                if let Some(message) = message {
                    self.expr_to(message, reg)?;
                } else {
                    self.load_constant(reg, Constant::String(String::new()), span);
                }
                self.emit(Op::RaiseAssert(reg), span);
                self.scope().patch(&passed);
            }
            StmtKind::Global(_) | StmtKind::Pass | StmtKind::Declare { .. } => {}
            StmtKind::Nonlocal(names) => {
                for name in names {
                    if !matches!(self.resolve(name), Place::Free(_)) {
                        return Err(error(
                            format!("no enclosing function binds nonlocal `{name}`"),
                            span,
                        ));
                    }
                }
            }
            StmtKind::Function(function) => {
                let reg = self.function(function)?;
                self.store_name(&function.name, reg, None, span);
            }
            StmtKind::Class(class) => {
                let reg = self.class(class)?;
                self.store_name(&class.name, reg, None, span);
            }
            StmtKind::Return(value) => self.return_stmt(value.as_ref(), span)?,
            StmtKind::Break | StmtKind::Continue => {
                self.leave_loop(matches!(stmt.kind, StmtKind::Break), span)?;
            }
            StmtKind::If {
                condition,
                then_body,
                elifs,
                else_body,
            } => self.if_stmt(condition, then_body, elifs, else_body, span)?,
            StmtKind::While {
                condition,
                body,
                else_body,
            } => {
                let start = self.scope().here();
                let exit = self.jump_if(condition, false)?;
                let head = self.scope().assigned.clone();
                self.loop_body(start, body, span)?;
                self.scope().patch(&exit);
                self.end_loop(else_body, head)?;
            }
            StmtKind::For {
                target,
                iter,
                body,
                else_body,
            } => self.for_stmt(target, iter, body, else_body, span)?,
            StmtKind::Try {
                body,
                handlers,
                else_body,
                finally_body,
            } => self.try_stmt(body, handlers, else_body, finally_body, span)?,
            StmtKind::With {
                items,
                body,
                is_async,
            } => self.with_stmt(items, body, *is_async, span)?,
            StmtKind::Raise(value) => {
                if let Some(value) = value {
                    let reg = self.expr(value)?;
                    self.emit(Op::Raise(reg), span);
                } else if let Some(reg) = self.scope().handled.last().copied() {
                    self.emit(Op::Reraise(reg), span);
                } else {
                    self.emit(Op::RaiseNothing, span);
                }
            }
            StmtKind::Import { module, alias } => {
                let reg = self.alloc();
                let index = self.scope().name(module);
                self.emit(Op::Import(reg, index), span);
                let bound = import_binding(module, alias.as_deref());
                if alias.is_none() && bound != module {
                    let index = self.scope().name(bound);
                    self.emit(Op::Import(reg, index), span);
                }
                self.store_name(bound, reg, None, span);
            }
            StmtKind::ImportFrom { module, names } => {
                let module = self.scope().name(module);
                for (name, alias) in names {
                    let reg = self.alloc();
                    let index = self.scope().name(name);
                    self.emit(Op::ImportFrom(reg, module, index), span);
                    self.store_name(alias.as_deref().unwrap_or(name), reg, None, span);
                }
            }
        }
        Ok(())
    }

    /// Compiles an `assert` of a test, which keeps the operands to show them.
    fn assert_shown(
        &mut self,
        condition: &'a Expr,
        message: Option<&'a Expr>,
        span: Span,
    ) -> Result<()> {
        let mark = self.scope().next;
        let mut shown: Vec<(&'a Expr, Reg)> = Vec::new();
        let mut equality = false;
        let passed = match &condition.kind {
            ExprKind::Logical {
                left,
                op: LogicalOp::And,
                right,
            } => {
                self.assert_shown(left, message, span)?;
                return self.assert_shown(right, message, span);
            }
            ExprKind::Binary { left, op, right } if op.is_comparison() => {
                equality = *op == BinaryOp::Eq;
                let first = self.expr(left)?;
                shown.push((left, first));
                let second = self.expr(right)?;
                shown.push((right, second));
                let result = self.alloc();
                self.emit(Op::Binary(*op, result, first, second), condition.span);
                self.emit(Op::JumpIfTrue(result, 0), condition.span)
            }
            ExprKind::Unary {
                op: UnaryOp::Not,
                expr,
            } => {
                let value = self.expr(expr)?;
                shown.push((expr, value));
                self.emit(Op::JumpIfFalse(value, 0), condition.span)
            }
            _ => {
                let value = self.expr(condition)?;
                shown.push((condition, value));
                self.emit(Op::JumpIfTrue(value, 0), condition.span)
            }
        };
        let start = self.alloc();
        if let Some(message) = message {
            self.expr_to(message, start)?;
        } else {
            self.load_constant(start, Constant::String(String::new()), span);
        }
        let count = self.scope().index(shown.len());
        for (expr, value) in shown {
            // A literal explains itself, so it has no text.
            let text = if is_literal(expr) {
                ""
            } else {
                &self.source.source[expr.span.range()]
            };
            let (name, copy) = (self.alloc(), self.alloc());
            self.load_constant(name, Constant::String(text.to_string()), span);
            self.emit(Op::Move(copy, value), span);
        }
        self.emit(Op::AssertValues(equality, start, count), span);
        self.scope().patch(&[passed]);
        self.scope().next = mark;
        Ok(())
    }

    fn assign(&mut self, name: &str, value: &'a Expr, span: Span) -> Result<()> {
        // Writing the result straight into the variable is safe only when the last
        // instruction of the expression is the single one that writes it.
        if writes_once(value)
            && let Place::Register(reg) = self.resolve(name)
            && self
                .declared(name)
                .is_none_or(|ty| !self.typed.needs_cast(&ty, value.span))
        {
            self.expr_to(value, reg)?;
            self.scope().assigned.insert(name.to_string());
            return Ok(());
        }
        let reg = self.expr(value)?;
        self.store_name(name, reg, Some(value.span), span);
        Ok(())
    }

    fn unpack(&mut self, targets: &'a [Expr], value: &'a Expr, span: Span) -> Result<()> {
        if let [target] = targets
            && let ExprKind::Tuple(names) = &target.kind
            && let ExprKind::Tuple(values) = &value.kind
            && names.len() == values.len()
            && !names.iter().chain(values).any(is_starred)
        {
            let mut regs = Vec::new();
            for value in values {
                let reg = self.alloc();
                self.expr_to(value, reg)?;
                regs.push(reg);
            }
            for (target, reg) in names.iter().zip(regs) {
                self.assign_target(target, reg, None, span)?;
            }
            return Ok(());
        }
        // A temporary keeps the value when one target is also part of the expression.
        let reg = self.alloc();
        self.expr_to(value, reg)?;
        for target in targets {
            self.assign_target(target, reg, Some(value.span), span)?;
        }
        Ok(())
    }

    fn assign_target(
        &mut self,
        target: &'a Expr,
        src: Reg,
        value: Option<Span>,
        span: Span,
    ) -> Result<()> {
        match &target.kind {
            ExprKind::Name(name) => self.store_name(name, src, value, span),
            ExprKind::Attr { target, name } => {
                let target = self.expr(target)?;
                let name = self.scope().name(name);
                self.emit(Op::SetAttr(target, name, src), span);
            }
            ExprKind::Index { target, index } => {
                let target = self.expr(target)?;
                let index = self.expr(index)?;
                self.emit(Op::SetIndex(target, index, src), span);
            }
            ExprKind::Tuple(items) | ExprKind::List(items) => {
                let start = self.alloc();
                for _ in 1..items.len() {
                    self.alloc();
                }
                if let Some(at) = items.iter().position(is_starred) {
                    let (before, after) = (u8::try_from(at), u8::try_from(items.len() - 1 - at));
                    let (Ok(before), Ok(after)) = (before, after) else {
                        return Err(error(
                            "too many expressions in star-unpacking assignment",
                            target.span,
                        ));
                    };
                    self.emit(Op::UnpackStar(src, start, before, after), span);
                } else {
                    let count = self.scope().index(items.len());
                    self.emit(Op::Unpack(src, start, count), span);
                }
                for (offset, item) in (start..).zip(items) {
                    let item = match &item.kind {
                        ExprKind::Starred(inner) => inner,
                        _ => item,
                    };
                    self.assign_target(item, offset, None, span)?;
                }
            }
            _ => return Err(error("invalid assignment target", target.span)),
        }
        Ok(())
    }

    fn aug_assign(
        &mut self,
        target: &'a Expr,
        op: BinaryOp,
        value: &'a Expr,
        span: Span,
    ) -> Result<()> {
        match &target.kind {
            ExprKind::Name(name) => {
                let declared = self.declared(name);
                let proven = declared.as_ref().is_none_or(|ty| {
                    matches!(op, BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul)
                        && matches!(ty, Type::Int | Type::Float)
                        && !self.typed.needs_cast(ty, value.span)
                });
                if let Place::Register(reg) = self.resolve(name)
                    && proven
                {
                    self.check_assigned(name, reg, target.span);
                    return self.aug_op(op, reg, value, span);
                }
                let reg = self.alloc();
                self.load_name(name, reg, target.span);
                self.aug_op(op, reg, value, span)?;
                let checked = declared.filter(|_| proven).map(|_| value.span);
                self.store_name(name, reg, checked, span);
            }
            ExprKind::Attr { target, name } => {
                let target = self.expr(target)?;
                let name = self.scope().name(name);
                let reg = self.alloc();
                self.emit(Op::GetAttr(reg, target, name), span);
                self.aug_op(op, reg, value, span)?;
                self.emit(Op::SetAttr(target, name, reg), span);
            }
            ExprKind::Index {
                target: collection,
                index,
            } => {
                let element = target.span;
                let target = self.expr(collection)?;
                let index = self.expr(index)?;
                let reg = self.alloc();
                self.emit(Op::Index(reg, target, index), span);
                self.aug_op(op, reg, value, span)?;
                self.check_element(element, reg);
                self.emit(Op::SetIndex(target, index, reg), span);
            }
            _ => return Err(error("invalid assignment target", target.span)),
        }
        Ok(())
    }

    fn aug_op(&mut self, op: BinaryOp, reg: Reg, value: &'a Expr, span: Span) -> Result<()> {
        if op == BinaryOp::Add && small_int(value).is_none() {
            let value = self.expr(value)?;
            self.emit(Op::AddAssign(reg, value), span);
            return Ok(());
        }
        self.binary(reg, reg, op, value, span)
    }

    fn return_stmt(&mut self, value: Option<&'a Expr>, span: Span) -> Result<()> {
        if self.scope().is_module {
            return Err(error("`return` outside function", span));
        }
        let return_type = self.scope().return_type.clone();
        let checked = value.map_or_else(
            || !matches!(return_type, Type::Any | Type::None),
            |value| self.typed.needs_cast(&return_type, value.span),
        );
        let blocks = self
            .scope()
            .blocks
            .iter()
            .any(|block| !matches!(block, Block::Loop { .. }));
        let Some(value) = value else {
            if checked {
                return self.return_none(&return_type, span);
            }
            self.unwind(0, span)?;
            self.emit(Op::ReturnNone, span);
            return Ok(());
        };
        let mut reg = self.expr(value)?;
        if checked || blocks {
            // Cleanup code may change the variable that holds the result.
            let copy = self.alloc();
            self.emit(Op::Move(copy, reg), span);
            reg = copy;
        }
        if checked {
            self.cast(reg, &return_type, span);
        }
        self.unwind(0, span)?;
        self.emit(Op::Return(reg), span);
        Ok(())
    }

    /// Returns `None` from a function whose annotation may forbid it.
    fn return_none(&mut self, return_type: &Type, span: Span) -> Result<()> {
        let reg = self.alloc();
        self.load_constant(reg, Constant::None, span);
        self.cast(reg, return_type, span);
        self.unwind(0, span)?;
        self.emit(Op::Return(reg), span);
        Ok(())
    }

    /// Emits the cleanup of every block above `depth`, innermost first.
    fn unwind(&mut self, depth: usize, span: Span) -> Result<()> {
        let saved = self.scope().blocks.clone();
        while self.scope().blocks.len() > depth {
            match self.scope().blocks.pop() {
                Some(Block::Handler) => {
                    self.emit(Op::PopHandler, span);
                }
                Some(Block::Finally(body)) => {
                    let assigned = self.scope().assigned.clone();
                    self.body(body)?;
                    self.scope().assigned = assigned;
                }
                Some(Block::With(manager, is_async)) => {
                    self.call_exit(manager, None, is_async, span);
                }
                Some(Block::Loop { .. }) | None => {}
            }
        }
        self.scope().blocks = saved;
        Ok(())
    }

    fn leave_loop(&mut self, is_break: bool, span: Span) -> Result<()> {
        let position = self
            .scope()
            .blocks
            .iter()
            .rposition(|block| matches!(block, Block::Loop { .. }));
        let Some(position) = position else {
            let word = if is_break { "break" } else { "continue" };
            return Err(Diagnostic::error(
                ErrorCode::UnexpectedToken,
                format!("`{word}` outside loop"),
                span,
            ));
        };
        self.unwind(position + 1, span)?;
        let jump = self.emit(Op::Jump(0), span);
        let scope = self.scope();
        let mut target = None;
        if let Block::Loop { start, breaks } = &mut scope.blocks[position] {
            if is_break {
                breaks.push(jump);
            } else {
                target = Some(*start);
            }
        }
        if let Some(start) = target {
            scope.patch_to(&[jump], start);
        }
        Ok(())
    }

    fn if_stmt(
        &mut self,
        condition: &'a Expr,
        then_body: &'a [Stmt],
        elifs: &'a [(Expr, Vec<Stmt>)],
        else_body: &'a [Stmt],
        span: Span,
    ) -> Result<()> {
        let mut ends = Vec::new();
        let mut outcomes = Vec::new();
        let arms = std::iter::once((condition, then_body)).chain(
            elifs
                .iter()
                .map(|(condition, body)| (condition, body.as_slice())),
        );
        let count = 1 + elifs.len();
        for (index, (condition, body)) in arms.enumerate() {
            let skip = self.jump_if(condition, false)?;
            let outcome = self.branch(body)?;
            let last = index + 1 == count && else_body.is_empty();
            if outcome.is_some() && !last {
                ends.push(self.emit(Op::Jump(0), span));
            }
            outcomes.push(outcome);
            self.scope().patch(&skip);
        }
        outcomes.push(self.branch(else_body)?);
        self.scope().patch(&ends);
        self.merge(outcomes);
        Ok(())
    }

    fn loop_body(&mut self, start: usize, body: &'a [Stmt], span: Span) -> Result<()> {
        self.scope().blocks.push(Block::Loop {
            start,
            breaks: Vec::new(),
        });
        self.branch(body)?;
        self.repeat(start, span);
        Ok(())
    }

    /// Continues a loop whose condition or iteration step is at `start`.
    fn repeat(&mut self, start: usize, span: Span) {
        let target = if let Op::ForIter(iterator, item) = self.scope().chunk.code[start] {
            // Take the next item here, then enter the body behind the first step and its exit.
            self.emit(Op::ForNext(iterator, item), span);
            start + 2
        } else {
            start
        };
        let back = self.emit(Op::Jump(0), span);
        self.scope().patch_to(&[back], target);
    }

    /// Closes a loop whose exit jumps to here. `known` is what is set where the loop is left.
    ///
    /// The `else` block runs behind the exit, and `break` jumps over it.
    fn end_loop(&mut self, else_body: &'a [Stmt], known: HashSet<String>) -> Result<()> {
        let Some(Block::Loop { breaks, .. }) = self.scope().blocks.pop() else {
            return Ok(());
        };
        self.scope().assigned.clone_from(&known);
        self.body(else_body)?;
        self.scope().patch(&breaks);
        // `break` skips the `else` block, so only what is known at the exit is certain.
        self.scope().assigned = known;
        Ok(())
    }

    fn for_stmt(
        &mut self,
        target: &'a Expr,
        iter: &'a Expr,
        body: &'a [Stmt],
        else_body: &'a [Stmt],
        span: Span,
    ) -> Result<()> {
        let iterator = self.alloc();
        let source = self.expr(iter)?;
        self.emit(Op::GetIter(iterator, source), iter.span);
        let before = self.scope().assigned.clone();
        let start = self.scope().here();
        let exit = self.next_item(iterator, target, span)?;
        self.loop_body(start, body, span)?;
        self.scope().patch(&[exit]);
        self.end_loop(else_body, before)
    }

    /// Emits one iteration step and returns the jump taken when the iterator is finished.
    fn next_item(&mut self, iterator: Reg, target: &'a Expr, span: Span) -> Result<usize> {
        if let ExprKind::Name(name) = &target.kind
            && let Place::Register(reg) = self.resolve(name)
            && self.declared(name).is_none()
        {
            self.emit(Op::ForIter(iterator, reg), span);
            let exit = self.emit(Op::Jump(0), span);
            self.scope().assigned.insert(name.clone());
            return Ok(exit);
        }
        let item = self.alloc();
        self.emit(Op::ForIter(iterator, item), span);
        let exit = self.emit(Op::Jump(0), span);
        self.assign_target(target, item, None, span)?;
        Ok(exit)
    }

    fn try_stmt(
        &mut self,
        body: &'a [Stmt],
        handlers: &'a [ExceptHandler],
        else_body: &'a [Stmt],
        finally_body: &'a [Stmt],
        span: Span,
    ) -> Result<()> {
        if finally_body.is_empty() {
            return self.try_except(body, handlers, else_body, span);
        }
        let exception = self.alloc();
        let before = self.scope().assigned.clone();
        let handler = self.emit(Op::PushHandler(exception, 0), span);
        self.scope().blocks.push(Block::Finally(finally_body));
        self.scope().blocks.push(Block::Handler);
        if handlers.is_empty() {
            self.body(body)?;
        } else {
            self.try_except(body, handlers, else_body, span)?;
        }
        self.scope().blocks.pop();
        self.scope().blocks.pop();
        self.emit(Op::PopHandler, span);
        let after = std::mem::replace(&mut self.scope().assigned, before);
        let end = {
            let raised = std::mem::replace(&mut self.scope().assigned, after);
            self.body(finally_body)?;
            let end = self.emit(Op::Jump(0), span);
            let done = std::mem::replace(&mut self.scope().assigned, raised);
            self.scope().patch(&[handler]);
            let start = self.scope().here();
            self.scope().handled.push(exception);
            self.body(finally_body)?;
            self.scope().handled.pop();
            self.emit(Op::Reraise(exception), span);
            self.scope().mark_handled(start, exception);
            self.scope().assigned = done;
            end
        };
        self.scope().patch(&[end]);
        Ok(())
    }

    fn try_except(
        &mut self,
        body: &'a [Stmt],
        handlers: &'a [ExceptHandler],
        else_body: &'a [Stmt],
        span: Span,
    ) -> Result<()> {
        let exception = self.alloc();
        let handler = self.emit(Op::PushHandler(exception, 0), span);
        let before = self.scope().assigned.clone();
        self.scope().blocks.push(Block::Handler);
        self.body(body)?;
        self.scope().blocks.pop();
        self.emit(Op::PopHandler, span);
        let mut outcomes = vec![self.branch(else_body)?];
        if body
            .last()
            .is_some_and(|stmt| matches!(stmt.kind, StmtKind::Return(_) | StmtKind::Raise(_)))
        {
            outcomes.clear();
        }
        let mut ends = vec![self.emit(Op::Jump(0), span)];
        self.scope().assigned = before;
        self.scope().patch(&[handler]);
        let start = self.scope().here();
        self.scope().handled.push(exception);
        let mut catches_all = false;
        for handler in handlers {
            let mark = self.scope().next;
            let mut skip = Vec::new();
            if let Some(kind) = &handler.kind {
                let expected = self.expr(kind)?;
                let matched = self.alloc();
                self.emit(
                    Op::MatchException(matched, exception, expected),
                    handler.span,
                );
                skip.push(self.emit(Op::JumpIfFalse(matched, 0), handler.span));
            } else {
                catches_all = true;
            }
            let outer = self.scope().assigned.clone();
            if let Some(alias) = &handler.alias {
                self.store_name(alias, exception, None, handler.span);
            }
            let outcome = self.branch(&handler.body)?;
            self.scope().assigned = outer;
            outcomes.push(outcome);
            ends.push(self.emit(Op::Jump(0), handler.span));
            self.scope().patch(&skip);
            self.scope().next = mark;
            if catches_all {
                break;
            }
        }
        if !catches_all {
            self.emit(Op::Reraise(exception), span);
        }
        self.scope().handled.pop();
        self.scope().mark_handled(start, exception);
        self.scope().patch(&ends);
        self.merge(outcomes);
        Ok(())
    }

    fn with_stmt(
        &mut self,
        items: &'a [(Expr, Option<Expr>)],
        body: &'a [Stmt],
        is_async: bool,
        span: Span,
    ) -> Result<()> {
        let Some(((manager, target), rest)) = items.split_first() else {
            return self.body(body);
        };
        let reg = self.alloc();
        self.expr_to(manager, reg)?;
        let entered = self.alloc();
        self.emit(Op::Move(entered, reg), span);
        let enter = if is_async { "__aenter__" } else { "__enter__" };
        let enter = self.scope().name(enter);
        self.emit(Op::CallMethod(entered, enter, 0), manager.span);
        if is_async {
            self.emit(Op::Await(entered, entered), manager.span);
        }
        let exception = self.alloc();
        let handler = self.emit(Op::PushHandler(exception, 0), span);
        self.scope().blocks.push(Block::With(reg, is_async));
        self.scope().blocks.push(Block::Handler);
        let before = self.scope().assigned.clone();
        if let Some(target) = target {
            self.assign_target(target, entered, None, span)?;
        }
        self.with_stmt(rest, body, is_async, span)?;
        self.scope().assigned = before;
        self.scope().blocks.pop();
        self.scope().blocks.pop();
        self.emit(Op::PopHandler, span);
        self.call_exit(reg, None, is_async, span);
        let end = self.emit(Op::Jump(0), span);
        self.scope().patch(&[handler]);
        let mark = self.scope().next;
        let start = self.scope().here();
        self.call_exit(reg, Some(exception), is_async, span);
        self.scope().mark_handled(start, exception);
        // `call_exit` leaves its result in the first free register.
        let suppressed = self.emit(Op::JumpIfTrue(mark, 0), span);
        self.emit(Op::Reraise(exception), span);
        self.scope().patch(&[end, suppressed]);
        Ok(())
    }

    /// Calls `__exit__` or `__aexit__` of the manager; the result lands in the first free register.
    fn call_exit(&mut self, manager: Reg, exception: Option<Reg>, is_async: bool, span: Span) {
        let mark = self.scope().next;
        let base = self.alloc();
        self.emit(Op::Move(base, manager), span);
        for index in 0..3 {
            let arg = self.alloc();
            match exception {
                Some(exception) if index == 0 => {
                    let name = self.scope().name("__class__");
                    self.emit(Op::GetAttr(arg, exception, name), span);
                }
                Some(exception) if index == 1 => {
                    self.emit(Op::Move(arg, exception), span);
                }
                _ => self.load_constant(arg, Constant::None, span),
            }
        }
        let exit = if is_async { "__aexit__" } else { "__exit__" };
        let exit = self.scope().name(exit);
        self.emit(Op::CallMethod(base, exit, 3), span);
        if is_async {
            self.emit(Op::Await(base, base), span);
        }
        self.scope().next = mark;
    }

    // Functions and classes --------------------------------------------------------------------

    /// Compiles a function and its decorators, and returns the register of the result.
    fn function(&mut self, function: &'a FunctionDef) -> Result<Reg> {
        let mut decorators = Vec::new();
        for decorator in &function.decorators {
            let reg = self.alloc();
            self.expr_to(decorator, reg)?;
            decorators.push((reg, decorator.span));
        }
        let returns = function
            .return_type
            .as_ref()
            .and_then(|ty| self.typed.env.resolve(ty));
        let return_type = returns.clone().unwrap_or(Type::Any);
        let mut scope = Scope::new(&function.name, self.source, false);
        let found = bindings(&function.body);
        scope.globals = found.globals;
        scope.nonlocals = found.nonlocals;
        scope.captured = captured(&function.body);
        scope.return_type = return_type.clone();
        scope.chunk.is_async = function.is_async;
        scope.chunk.returns = returns;
        for (name, annotation) in declared_types(&function.body) {
            if let Some(ty) = self.typed.env.resolve(&annotation) {
                scope.declared.insert(name, ty);
            }
        }
        let reg = self.closure(
            &function.params,
            scope,
            found.locals,
            function.span,
            |this| {
                this.body(&function.body)?;
                if function
                    .body
                    .last()
                    .is_some_and(|stmt| matches!(stmt.kind, StmtKind::Return(_)))
                {
                    return Ok(());
                }
                if matches!(return_type, Type::Any | Type::None) {
                    this.emit(Op::ReturnNone, function.span);
                    return Ok(());
                }
                this.return_none(&return_type, function.span)
            },
        )?;
        let mut result = reg;
        for (decorator, span) in decorators.into_iter().rev() {
            // The decorated value already sits right after its decorator.
            if result != decorator + 1 {
                self.emit(Op::Move(decorator + 1, result), span);
            }
            self.emit(Op::Call(decorator, 1), span);
            result = decorator;
        }
        Ok(result)
    }

    /// Compiles a nested function body and emits the instruction that creates the closure.
    fn closure(
        &mut self,
        params: &'a [Param],
        mut scope: Scope<'a>,
        locals: Vec<String>,
        span: Span,
        body: impl FnOnce(&mut Self) -> Result<()>,
    ) -> Result<Reg> {
        let result = self.alloc();
        let first_default = self.scope().next;
        let mut defaults = 0;
        for param in params {
            let default = if let Some(default) = &param.default {
                let reg = self.alloc();
                self.expr_to(default, reg)?;
                defaults += 1;
                Some(defaults - 1)
            } else {
                None
            };
            let ty = param
                .annotation
                .as_ref()
                .and_then(|ty| self.typed.env.resolve(ty))
                .unwrap_or(Type::Any);
            if !ty.is_any() && matches!(param.kind, ParamKind::Normal | ParamKind::KeywordOnly) {
                scope.declared.insert(param.name.clone(), ty.clone());
            }
            scope.chunk.params.push(ParamInfo {
                name: param.name.clone(),
                kind: param.kind,
                ty,
                default,
            });
        }
        let mut cells = Vec::new();
        for name in params.iter().map(|param| param.name.clone()) {
            let reg = scope.alloc();
            scope.assigned.insert(name.clone());
            if scope.captured.contains(&name) {
                cells.push(reg);
                scope.places.insert(name, Place::Cell(reg));
            } else {
                scope.places.insert(name, Place::Register(reg));
            }
        }
        for name in locals {
            if scope.places.contains_key(&name) {
                continue;
            }
            let reg = scope.alloc();
            let place = if scope.captured.contains(&name) {
                cells.push(reg);
                Place::Cell(reg)
            } else {
                Place::Register(reg)
            };
            scope.places.insert(name, place);
        }
        scope.chunk.locals = scope.next;
        for reg in cells {
            scope.emit(Op::NewCell(reg), span);
        }
        self.scopes.push(scope);
        body(self)?;
        let chunk = self.finish_scope(span)?;
        let parent = self.scope();
        let index = parent.index(parent.chunk.functions.len());
        parent.chunk.functions.push(Arc::new(chunk));
        parent.emit(Op::MakeFunction(result, index, first_default), span);
        parent.next = first_default;
        Ok(result)
    }

    fn class(&mut self, class: &'a ClassDef) -> Result<Reg> {
        let mut decorators = Vec::new();
        for decorator in &class.decorators {
            let reg = self.alloc();
            self.expr_to(decorator, reg)?;
            decorators.push((reg, decorator.span));
        }
        let reg = self.alloc();
        let first_base = self.scope().next;
        for base in &class.bases {
            let reg = self.alloc();
            self.expr_to(base, reg)?;
        }
        let name = self.scope().name(&class.name);
        let count = self.scope().index(class.bases.len());
        self.emit(Op::MakeClass(reg, name, first_base), class.span);
        self.emit(Op::Arity(count), class.span);
        self.scope().next = first_base;
        self.scope().overlays.push(Overlay {
            names: HashMap::new(),
            is_class: true,
        });
        for (name, annotation, in_body) in rsl_types::class_fields(class) {
            if let Some(ty) = self.typed.env.resolve(annotation) {
                let index = self.type_index(&ty);
                let name = self.scope().name(name);
                self.emit(Op::DeclareField(in_body, reg, name, index), annotation.span);
            }
        }
        for stmt in &class.body {
            let (name, value) = match &stmt.kind {
                StmtKind::Pass | StmtKind::Declare { .. } => continue,
                StmtKind::Expr(expr) if matches!(expr.kind, ExprKind::String(_)) => continue,
                StmtKind::Function(function) => (&function.name, self.function(function)?),
                StmtKind::Class(inner) => (&inner.name, self.class(inner)?),
                StmtKind::Assign {
                    name,
                    annotation,
                    value,
                }
                | StmtKind::Const {
                    name,
                    annotation,
                    value,
                } => {
                    let reg = self.alloc();
                    self.expr_to(value, reg)?;
                    if let Some(ty) = annotation
                        .as_ref()
                        .and_then(|ty| self.typed.env.resolve(ty))
                        && self.typed.needs_cast(&ty, value.span)
                        // `dataclass` checks defaults itself, after it has replaced `field()`.
                        && class.decorators.is_empty()
                    {
                        self.cast(reg, &ty, stmt.span);
                    }
                    (name, reg)
                }
                _ => {
                    return Err(error(
                        "a class body may contain only methods and assignments",
                        stmt.span,
                    ));
                }
            };
            let index = self.scope().name(name);
            self.emit(Op::SetMember(reg, index, value), stmt.span);
            self.scope().next = self.scope().next.max(value + 1);
            if let Some(overlay) = self.scope().overlays.last_mut() {
                overlay.names.insert(name.clone(), Place::Register(value));
            }
        }
        self.scope().overlays.pop();
        let mut result = reg;
        for (decorator, span) in decorators.into_iter().rev() {
            if result != decorator + 1 {
                self.emit(Op::Move(decorator + 1, result), span);
            }
            self.emit(Op::Call(decorator, 1), span);
            result = decorator;
        }
        Ok(result)
    }

    // Conditions -------------------------------------------------------------------------------

    /// Emits a jump taken when the truth of `expr` equals `when`; otherwise falls through.
    fn jump_if(&mut self, expr: &'a Expr, when: bool) -> Result<Vec<usize>> {
        let mark = self.scope().next;
        let jumps = self.jump_if_inner(expr, when)?;
        self.scope().next = mark;
        Ok(jumps)
    }

    fn jump_if_inner(&mut self, expr: &'a Expr, when: bool) -> Result<Vec<usize>> {
        match &expr.kind {
            ExprKind::Unary {
                op: UnaryOp::Not,
                expr,
            } => return self.jump_if(expr, !when),
            ExprKind::Logical { left, op, right } => {
                // `and` is decided by the first false operand, `or` by the first true one.
                let decisive = *op == LogicalOp::Or;
                let mut first = self.jump_if(left, decisive)?;
                let assigned = self.scope().assigned.clone();
                let second = self.jump_if(right, when)?;
                self.scope().assigned = assigned;
                if decisive == when {
                    first.extend(second);
                    return Ok(first);
                }
                self.scope().patch(&first);
                return Ok(second);
            }
            ExprKind::Binary { left, op, right } => {
                if let Some(test) = self.comparison(left, *op, right)? {
                    self.emit(test, expr.span);
                    let failed = self.emit(Op::Jump(0), expr.span);
                    if !when {
                        return Ok(vec![failed]);
                    }
                    let passed = self.emit(Op::Jump(0), expr.span);
                    self.scope().patch(&[failed]);
                    return Ok(vec![passed]);
                }
            }
            _ => {}
        }
        let reg = self.expr(expr)?;
        let jump = if when {
            Op::JumpIfTrue(reg, 0)
        } else {
            Op::JumpIfFalse(reg, 0)
        };
        Ok(vec![self.emit(jump, expr.span)])
    }

    /// Compiles the operands of a fused comparison.
    fn comparison(&mut self, left: &'a Expr, op: BinaryOp, right: &'a Expr) -> Result<Option<Op>> {
        if !matches!(
            op,
            BinaryOp::Lt
                | BinaryOp::LtEq
                | BinaryOp::Gt
                | BinaryOp::GtEq
                | BinaryOp::Eq
                | BinaryOp::NotEq
        ) {
            return Ok(None);
        }
        let left = self.expr(left)?;
        if let Some(value) = small_int(right) {
            return Ok(Some(match op {
                BinaryOp::Lt => Op::IfLtInt(left, value),
                BinaryOp::LtEq => Op::IfLeInt(left, value),
                BinaryOp::Gt => Op::IfGtInt(left, value),
                BinaryOp::GtEq => Op::IfGeInt(left, value),
                BinaryOp::Eq => Op::IfEqInt(left, value),
                _ => Op::IfNeInt(left, value),
            }));
        }
        let right = self.expr(right)?;
        Ok(Some(match op {
            BinaryOp::Lt => Op::IfLt(left, right),
            BinaryOp::LtEq => Op::IfLe(left, right),
            BinaryOp::Gt => Op::IfLt(right, left),
            BinaryOp::GtEq => Op::IfLe(right, left),
            BinaryOp::Eq => Op::IfEq(left, right),
            _ => Op::IfNe(left, right),
        }))
    }

    // Expressions ------------------------------------------------------------------------------

    /// Compiles an expression into a variable register or a new temporary.
    ///
    /// Nothing inside an expression rebinds a register variable, so operands need no copy.
    fn expr(&mut self, expr: &'a Expr) -> Result<Reg> {
        if let ExprKind::Name(name) = &expr.kind
            && let Place::Register(reg) = self.resolve(name)
        {
            self.check_assigned(name, reg, expr.span);
            return Ok(reg);
        }
        let reg = self.alloc();
        self.expr_to(expr, reg)?;
        Ok(reg)
    }

    fn load_constant(&mut self, dst: Reg, constant: Constant, span: Span) {
        let index = self.scope().constant(constant);
        self.emit(Op::LoadConst(dst, index), span);
    }

    /// Compiles an expression so that its value ends in `dst`.
    fn expr_to(&mut self, expr: &'a Expr, dst: Reg) -> Result<()> {
        let mark = self.scope().next;
        self.expr_into(expr, dst)?;
        self.scope().next = mark;
        Ok(())
    }

    fn expr_into(&mut self, expr: &'a Expr, dst: Reg) -> Result<()> {
        let span = expr.span;
        match &expr.kind {
            ExprKind::Int(value) => {
                if let Ok(value) = i32::try_from(*value) {
                    self.emit(Op::LoadInt(dst, value), span);
                } else {
                    self.load_constant(dst, Constant::Int(*value), span);
                }
            }
            ExprKind::BigInt(value) => {
                self.load_constant(dst, Constant::BigInt(value.clone()), span);
            }
            ExprKind::Float(value) => self.load_constant(dst, Constant::Float(*value), span),
            ExprKind::String(value) => {
                self.load_constant(dst, Constant::String(value.clone()), span);
            }
            ExprKind::Bytes(value) => {
                self.load_constant(dst, Constant::Bytes(value.clone()), span);
            }
            ExprKind::Bool(value) => self.load_constant(dst, Constant::Bool(*value), span),
            ExprKind::None => self.load_constant(dst, Constant::None, span),
            ExprKind::Name(name)
                if &*self.source.name == "<logging>"
                    && matches!(&**name, "__exception__" | "__caller__") =>
            {
                self.emit(Op::Context(dst, name == "__caller__"), span);
            }
            ExprKind::Name(name) => self.load_name(name, dst, span),
            ExprKind::List(items) | ExprKind::Tuple(items) | ExprKind::Set(items)
                if items.iter().any(is_starred) =>
            {
                self.spread_display(expr, items, dst)?;
            }
            ExprKind::List(items) | ExprKind::Tuple(items) | ExprKind::Set(items) => {
                self.sequence(expr, items, dst)?;
            }
            ExprKind::Dict(pairs)
                if pairs
                    .iter()
                    .any(|(key, _)| matches!(key.kind, ExprKind::DictSpread)) =>
            {
                self.spread_dict(pairs, dst, span)?;
            }
            ExprKind::Dict(pairs) => self.dict(pairs, dst, span)?,
            ExprKind::Starred(_) | ExprKind::DictSpread => {
                return Err(error("can't use starred expression here", span));
            }
            ExprKind::Slice { lower, upper, step } => {
                let start = self.scope().next;
                for bound in [lower, upper, step] {
                    let reg = self.alloc();
                    if let Some(bound) = bound {
                        self.expr_to(bound, reg)?;
                    } else {
                        self.load_constant(reg, Constant::None, span);
                    }
                }
                self.emit(Op::MakeSlice(dst, start), span);
            }
            ExprKind::Lambda { params, body } => {
                let mut scope = Scope::new("<lambda>", self.source, false);
                captured_by_expr(body, &mut scope.captured);
                let reg = self.closure(params, scope, Vec::new(), span, |this| {
                    let reg = this.expr(body)?;
                    this.emit(Op::Return(reg), body.span);
                    Ok(())
                })?;
                self.emit(Op::Move(dst, reg), span);
            }
            ExprKind::IfElse {
                condition,
                then,
                otherwise,
            } => {
                let skip = self.jump_if(condition, false)?;
                let assigned = self.scope().assigned.clone();
                self.expr_to(then, dst)?;
                let end = self.emit(Op::Jump(0), span);
                self.scope().patch(&skip);
                self.scope().assigned.clone_from(&assigned);
                self.expr_to(otherwise, dst)?;
                self.scope().assigned = assigned;
                self.scope().patch(&[end]);
            }
            ExprKind::Logical { left, op, right } => {
                self.expr_to(left, dst)?;
                let end = match op {
                    LogicalOp::And => self.emit(Op::JumpIfFalse(dst, 0), span),
                    LogicalOp::Or => self.emit(Op::JumpIfTrue(dst, 0), span),
                };
                let assigned = self.scope().assigned.clone();
                self.expr_to(right, dst)?;
                self.scope().assigned = assigned;
                self.scope().patch(&[end]);
            }
            ExprKind::Chain { first, rest } => {
                let mut left = self.expr(first)?;
                let mut ends = Vec::new();
                let assigned = self.scope().assigned.clone();
                for (index, (op, operand)) in rest.iter().enumerate() {
                    let right = self.expr(operand)?;
                    self.emit(Op::Binary(*op, dst, left, right), span);
                    if index + 1 < rest.len() {
                        ends.push(self.emit(Op::JumpIfFalse(dst, 0), span));
                    }
                    left = right;
                }
                self.scope().assigned = assigned;
                self.scope().patch(&ends);
            }
            ExprKind::Comprehension {
                kind,
                element,
                value,
                clauses,
            } => self.comprehension(*kind, element, value.as_deref(), clauses, dst, span)?,
            ExprKind::Format(parts) => self.format(parts, dst, span)?,
            ExprKind::Unary { op, expr } => {
                if *op == UnaryOp::Minus
                    && let ExprKind::Int(value) = expr.kind
                    && let Some(value) = value.checked_neg().and_then(|it| i32::try_from(it).ok())
                {
                    self.emit(Op::LoadInt(dst, value), span);
                    return Ok(());
                }
                let reg = self.expr(expr)?;
                self.emit(Op::Unary(*op, dst, reg), span);
            }
            ExprKind::Binary { left, op, right } => {
                let left = self.expr(left)?;
                self.binary(dst, left, *op, right, span)?;
            }
            ExprKind::Call { callee, args } => {
                // A call leaves its result in its first register, so reuse `dst` when it is last.
                // A variable is not reused, because the arguments may still read it.
                let scope = self.scope();
                let base = if dst >= scope.chunk.locals && dst + 1 == scope.next {
                    dst
                } else {
                    self.alloc()
                };
                let reg = self.call(callee, args, base, span)?;
                if reg != dst {
                    self.emit(Op::Move(dst, reg), span);
                }
            }
            ExprKind::Index { target, index } => {
                let target = self.expr(target)?;
                let index = self.expr(index)?;
                self.emit(Op::Index(dst, target, index), span);
            }
            ExprKind::Attr { target, name } => {
                let target = self.expr(target)?;
                let name = self.scope().name(name);
                self.emit(Op::GetAttr(dst, target, name), span);
            }
            ExprKind::Await(inner) => {
                let reg = self.expr(inner)?;
                self.emit(Op::Await(dst, reg), span);
            }
        }
        Ok(())
    }

    fn binary(
        &mut self,
        dst: Reg,
        left: Reg,
        op: BinaryOp,
        right: &'a Expr,
        span: Span,
    ) -> Result<()> {
        if let Some(value) = small_int(right) {
            match op {
                BinaryOp::Add => {
                    self.emit(Op::AddInt(dst, left, value), span);
                    return Ok(());
                }
                BinaryOp::Sub => {
                    self.emit(Op::SubInt(dst, left, value), span);
                    return Ok(());
                }
                op if is_arithmetic(op) => {
                    self.emit(Op::BinaryInt(op, dst, left, value), span);
                    return Ok(());
                }
                _ => {}
            }
        }
        if let ExprKind::Float(value) = right.kind
            && is_arithmetic(op)
        {
            let index = self.scope().constant(Constant::Float(value));
            self.emit(Op::BinaryConst(op, dst, left, index), span);
            return Ok(());
        }
        let right = self.expr(right)?;
        let op = match op {
            BinaryOp::Add => Op::Add(dst, left, right),
            BinaryOp::Sub => Op::Sub(dst, left, right),
            BinaryOp::Mul => Op::Mul(dst, left, right),
            op => Op::Binary(op, dst, left, right),
        };
        self.emit(op, span);
        Ok(())
    }

    fn sequence(&mut self, expr: &'a Expr, items: &'a [Expr], dst: Reg) -> Result<()> {
        let span = expr.span;
        let is_tuple = matches!(expr.kind, ExprKind::Tuple(_));
        let first = if is_tuple {
            items
        } else {
            &items[..items.len().min(LITERAL_CHUNK)]
        };
        let start = self.scope().next;
        for item in first {
            let reg = self.alloc();
            self.expr_to(item, reg)?;
        }
        let count = self.scope().index(first.len());
        self.emit(
            match expr.kind {
                ExprKind::Tuple(_) => Op::MakeTuple(dst, start, count),
                ExprKind::Set(_) => Op::MakeSet(dst, start, count),
                _ => Op::MakeList(dst, start, count),
            },
            span,
        );
        self.scope().next = start;
        for item in &items[first.len()..] {
            let reg = self.expr(item)?;
            self.emit(Op::Append(dst, reg), span);
            self.scope().next = start;
        }
        Ok(())
    }

    /// Builds a list, tuple, or set with `*items` parts. The result is written last.
    fn spread_display(&mut self, expr: &'a Expr, items: &'a [Expr], dst: Reg) -> Result<()> {
        let span = expr.span;
        let mark = self.scope().next;
        let built = self.alloc();
        let make = match expr.kind {
            ExprKind::Set(_) => Op::MakeSet(built, 0, 0),
            _ => Op::MakeList(built, 0, 0),
        };
        self.emit(make, span);
        for item in items {
            let item_mark = self.scope().next;
            if let ExprKind::Starred(inner) = &item.kind {
                let reg = self.expr(inner)?;
                self.emit(Op::Splat(built, reg), item.span);
            } else {
                let reg = self.expr(item)?;
                self.emit(Op::Append(built, reg), item.span);
            }
            self.scope().next = item_mark;
        }
        if matches!(expr.kind, ExprKind::Tuple(_)) {
            self.emit(Op::ToTuple(dst, built), span);
        } else {
            self.emit(Op::Move(dst, built), span);
        }
        self.scope().next = mark;
        Ok(())
    }

    /// Builds a dict with `**mapping` parts. Later entries replace earlier ones.
    fn spread_dict(&mut self, pairs: &'a [(Expr, Expr)], dst: Reg, span: Span) -> Result<()> {
        let mark = self.scope().next;
        let built = self.alloc();
        self.emit(Op::MakeDict(built, 0, 0), span);
        for (key, value) in pairs {
            let pair_mark = self.scope().next;
            if matches!(key.kind, ExprKind::DictSpread) {
                let reg = self.expr(value)?;
                self.emit(Op::MergeDict(built, reg), value.span);
            } else {
                let key = self.expr(key)?;
                let value = self.expr(value)?;
                self.emit(Op::DictSet(built, key, value), span);
            }
            self.scope().next = pair_mark;
        }
        self.emit(Op::Move(dst, built), span);
        self.scope().next = mark;
        Ok(())
    }

    fn dict(&mut self, pairs: &'a [(Expr, Expr)], dst: Reg, span: Span) -> Result<()> {
        let (first, rest) = pairs.split_at(pairs.len().min(LITERAL_CHUNK));
        let start = self.scope().next;
        for (key, value) in first {
            let key_reg = self.alloc();
            self.expr_to(key, key_reg)?;
            let value_reg = self.alloc();
            self.expr_to(value, value_reg)?;
        }
        let count = self.scope().index(first.len());
        self.emit(Op::MakeDict(dst, start, count), span);
        self.scope().next = start;
        for (key, value) in rest {
            let key = self.expr(key)?;
            let value = self.expr(value)?;
            self.emit(Op::DictSet(dst, key, value), span);
            self.scope().next = start;
        }
        Ok(())
    }

    fn format(&mut self, parts: &'a [FormatPart], dst: Reg, span: Span) -> Result<()> {
        let start = self.scope().next;
        for part in parts {
            let reg = self.alloc();
            match part {
                FormatPart::Text(text) => {
                    self.load_constant(reg, Constant::String(text.clone()), span);
                }
                FormatPart::Value {
                    expr,
                    repr: false,
                    spec,
                } if spec.is_empty() => self.expr_to(expr, reg)?,
                FormatPart::Value { expr, repr, spec } => {
                    let value = self.expr(expr)?;
                    let spec = if spec.is_empty() {
                        NO_NAME
                    } else {
                        self.scope().constant(Constant::String(spec.clone()))
                    };
                    self.emit(Op::Format(*repr, reg, value, spec), expr.span);
                    self.scope().next = reg + 1;
                }
            }
        }
        let count = self.scope().index(parts.len());
        self.emit(Op::Concat(dst, start, count), span);
        Ok(())
    }

    fn comprehension(
        &mut self,
        kind: ComprehensionKind,
        element: &'a Expr,
        value: Option<&'a Expr>,
        clauses: &'a [Clause],
        dst: Reg,
        span: Span,
    ) -> Result<()> {
        let result = self.alloc();
        self.emit(
            match kind {
                ComprehensionKind::List => Op::MakeList(result, 0, 0),
                ComprehensionKind::Set => Op::MakeSet(result, 0, 0),
                ComprehensionKind::Dict => Op::MakeDict(result, 0, 0),
            },
            span,
        );
        let depth = self.scope().overlays.len();
        self.clauses(clauses, &mut |this| {
            if let Some(value) = value {
                let key = this.expr(element)?;
                let value = this.expr(value)?;
                this.emit(Op::DictSet(result, key, value), span);
            } else {
                let item = this.expr(element)?;
                this.emit(Op::Append(result, item), span);
            }
            Ok(())
        })?;
        self.scope().overlays.truncate(depth);
        self.emit(Op::Move(dst, result), span);
        Ok(())
    }

    fn clauses(
        &mut self,
        clauses: &'a [Clause],
        body: &mut dyn FnMut(&mut Self) -> Result<()>,
    ) -> Result<()> {
        let Some((clause, rest)) = clauses.split_first() else {
            return body(self);
        };
        let iterator = self.alloc();
        // The iterable is evaluated before its own variables exist.
        let source = self.expr(&clause.iter)?;
        self.emit(Op::GetIter(iterator, source), clause.iter.span);
        let mut names = HashMap::new();
        let mut targets = Vec::new();
        rsl_types::target_names(&clause.target, &mut |name| targets.push(name.to_string()));
        for name in targets {
            let reg = self.alloc();
            let place = if self.scope().captured.contains(&name) {
                self.emit(Op::LoadInt(reg, 0), clause.target.span);
                self.emit(Op::NewCell(reg), clause.target.span);
                Place::Cell(reg)
            } else {
                Place::Register(reg)
            };
            names.insert(name, place);
        }
        self.scope().overlays.push(Overlay {
            names,
            is_class: false,
        });
        let assigned = self.scope().assigned.clone();
        let start = self.scope().here();
        let exit = self.next_item(iterator, &clause.target, clause.target.span)?;
        let mut skips = Vec::new();
        for filter in &clause.filters {
            skips.extend(self.jump_if(filter, false)?);
        }
        self.clauses(rest, body)?;
        self.scope().patch(&skips);
        self.repeat(start, clause.target.span);
        self.scope().patch(&[exit]);
        self.scope().assigned = assigned;
        Ok(())
    }

    /// Compiles a call whose frame starts at `base`, the last used register, and returns `base`.
    fn call(&mut self, callee: &'a Expr, args: &'a [Arg], base: Reg, span: Span) -> Result<Reg> {
        if args.is_empty()
            && matches!(&callee.kind, ExprKind::Name(name) if name == "super")
            && self.resolve("super") == Place::Global
        {
            self.super_proxy(base, span)?;
            return Ok(base);
        }
        let spread = args
            .iter()
            .any(|arg| matches!(arg, Arg::Star(_) | Arg::DoubleStar(_)));
        let keywords: Vec<String> = args
            .iter()
            .filter_map(|arg| match arg {
                Arg::Keyword(name, _) => Some(name.clone()),
                _ => None,
            })
            .collect();
        if !spread
            && keywords.is_empty()
            && let ExprKind::Attr { target, name } = &callee.kind
        {
            // Arguments cannot rebind a register variable, so the call reads it directly.
            let variable = match &target.kind {
                ExprKind::Name(receiver) => match self.resolve(receiver) {
                    Place::Register(reg) => {
                        self.check_assigned(receiver, reg, target.span);
                        Some(reg)
                    }
                    _ => None,
                },
                _ => None,
            };
            let short = u8::try_from(args.len()).ok();
            if let (Some(receiver), Some(count)) = (variable, short) {
                self.args(args)?;
                let name = self.scope().name(name);
                self.emit(Op::CallMethodOn(count, base, receiver, name), span);
            } else {
                self.expr_to(target, base)?;
                let count = self.args(args)?;
                let name = self.scope().name(name);
                self.emit(Op::CallMethod(base, name, count), span);
            }
            self.scope().next = base + 1;
            return Ok(base);
        }
        self.expr_to(callee, base)?;
        if spread {
            self.spread_args(args, span)?;
            self.emit(Op::CallSpread(base), span);
        } else {
            let count = self.args(args)?;
            if keywords.is_empty() {
                self.emit(Op::Call(base, count), span);
            } else {
                let scope = self.scope();
                let index = scope.index(scope.chunk.keywords.len());
                scope.chunk.keywords.push(keywords);
                scope.emit(Op::CallKeywords(base, count, index), span);
            }
        }
        self.scope().next = base + 1;
        Ok(base)
    }

    fn args(&mut self, args: &'a [Arg]) -> Result<u16> {
        for arg in args {
            let reg = self.alloc();
            self.expr_to(arg.expr(), reg)?;
            self.check_element(arg.expr().span, reg);
        }
        Ok(self.scope().index(args.len()))
    }

    /// Checks a value before it is put into a typed collection, unless it is proven.
    fn check_element(&mut self, value: Span, reg: Reg) {
        if let Some(ty) = self.typed.element_check(value).cloned() {
            self.cast(reg, &ty, value);
        }
    }

    /// Builds one list and one dict from arguments that contain `*` or `**`.
    fn spread_args(&mut self, args: &'a [Arg], span: Span) -> Result<()> {
        let list = self.alloc();
        let dict = self.alloc();
        self.emit(Op::MakeList(list, 0, 0), span);
        self.emit(Op::MakeDict(dict, 0, 0), span);
        for arg in args {
            let mark = self.scope().next;
            match arg {
                Arg::Positional(expr) => {
                    let reg = self.expr(expr)?;
                    self.emit(Op::Append(list, reg), expr.span);
                }
                Arg::Star(expr) => {
                    let reg = self.expr(expr)?;
                    self.emit(Op::Extend(list, reg), expr.span);
                }
                Arg::DoubleStar(expr) => {
                    let reg = self.expr(expr)?;
                    self.emit(Op::Extend(dict, reg), expr.span);
                }
                Arg::Keyword(name, expr) => {
                    let key = self.alloc();
                    self.load_constant(key, Constant::String(name.clone()), expr.span);
                    let reg = self.expr(expr)?;
                    self.emit(Op::DictSet(dict, key, reg), expr.span);
                }
            }
            self.scope().next = mark;
        }
        Ok(())
    }

    fn super_proxy(&mut self, dst: Reg, span: Span) -> Result<()> {
        let receiver = self
            .scope()
            .chunk
            .params
            .first()
            .map(|param| param.name.clone());
        let Some(receiver) = receiver.filter(|_| !self.scope().is_module) else {
            return Err(error("super() requires a method call", span));
        };
        self.load_name(&receiver, dst, span);
        self.emit(Op::Super(dst, dst), span);
        Ok(())
    }
}

fn error(message: impl Into<String>, span: Span) -> Diagnostic {
    Diagnostic::error(ErrorCode::UnexpectedToken, message, span)
}

fn is_builtin(name: &str) -> bool {
    rsl_types::BUILTINS.contains(&name)
        || rsl_types::EXCEPTIONS
            .iter()
            .any(|(exception, _)| *exception == name)
}

/// Operators of `BinaryInt` and `BinaryConst`.
const fn is_arithmetic(op: BinaryOp) -> bool {
    !op.is_comparison()
}

const fn is_starred(expr: &Expr) -> bool {
    matches!(expr.kind, ExprKind::Starred(_))
}

/// Integer literal that fits the immediate operand of an instruction.
fn small_int(expr: &Expr) -> Option<i16> {
    match &expr.kind {
        ExprKind::Int(value) => i16::try_from(*value).ok(),
        ExprKind::Unary {
            op: UnaryOp::Minus,
            expr,
        } => small_int(expr).and_then(i16::checked_neg),
        _ => None,
    }
}

const fn writes_once(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Logical { .. }
        | ExprKind::IfElse { .. }
        | ExprKind::Chain { .. }
        | ExprKind::Lambda { .. } => false,
        ExprKind::List(items) | ExprKind::Set(items) => items.len() <= LITERAL_CHUNK,
        ExprKind::Dict(pairs) => pairs.len() <= LITERAL_CHUNK,
        _ => true,
    }
}

const fn is_literal(expr: &Expr) -> bool {
    matches!(
        expr.kind,
        ExprKind::Int(_)
            | ExprKind::Float(_)
            | ExprKind::String(_)
            | ExprKind::Bytes(_)
            | ExprKind::Bool(_)
            | ExprKind::None
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use rsl_bytecode::disassemble;

    fn listing(source: &str) -> String {
        let output = compile_source(source);
        assert!(
            output.diagnostics.diagnostics().is_empty(),
            "{:?}",
            output.diagnostics.diagnostics()
        );
        disassemble(&output.module.unwrap_or_else(|| panic!("compiled module")))
    }

    #[test]
    fn compiles_add_function() {
        insta::assert_snapshot!(listing(
            "def add(a: int, b: int) -> int:\n    return a + b\nprint(add(1, 2))\n"
        ));
    }

    #[test]
    fn inserts_cast_only_on_dynamic_boundary() {
        assert!(!listing("n: int = 1\nn = n + 1\nprint(n)\n").contains("Cast"));
        assert!(listing("x = 1\nn: int = x\nprint(n)\n").contains("Cast"));
    }

    #[test]
    fn checks_only_names_that_may_be_unset() {
        assert!(!listing("def f(a):\n    b = a\n    return b\n").contains("CheckLocal"));
        assert!(
            listing("def f(a):\n    if a:\n        b = 1\n    return b\n").contains("CheckLocal")
        );
    }
}
