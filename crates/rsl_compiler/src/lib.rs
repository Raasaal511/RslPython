//! AST to bytecode compiler.

use std::collections::HashMap;

use rsl_ast::{
    BinaryOp, ClassDef, ExceptHandler, Expr, ExprKind, FunctionDef, LogicalOp, Module, Stmt,
    StmtKind, UnaryOp,
};
use rsl_bytecode::{Chunk, ClassDesc, Constant, ModuleBytecode, Op, TypeTag};
use rsl_diagnostics::{Diagnostic, DiagnosticBag, Span};
use rsl_parser::parse;
use rsl_types::{Flow, Type, TypeEnv, TypedModule, check_module_in, flow};

/// Compiler output.
#[derive(Clone, Debug)]
pub struct CompileOutput {
    /// Compiled module, if compilation succeeded.
    pub module: Option<ModuleBytecode>,
    /// Diagnostics from parse, type check, or compile.
    pub diagnostics: DiagnosticBag,
    /// Global types after a successful check.
    pub globals: TypeEnv,
}

/// Parses, checks, and compiles source.
#[must_use]
pub fn compile_source(source: &str) -> CompileOutput {
    compile_source_in(source, &TypeEnv::default())
}

/// Parses, checks, and compiles source against a persistent type environment.
#[must_use]
pub fn compile_source_in(source: &str, env: &TypeEnv) -> CompileOutput {
    let parsed = parse(source);
    let mut diagnostics = parsed.diagnostics;
    if diagnostics.has_errors() {
        return CompileOutput {
            module: Option::None,
            diagnostics,
            globals: env.clone(),
        };
    }
    let typed = check_module_in(&parsed.module, env);
    for diagnostic in typed.diagnostics.diagnostics() {
        diagnostics.push(diagnostic.clone());
    }
    if diagnostics.has_errors() {
        return CompileOutput {
            module: Option::None,
            diagnostics,
            globals: env.clone(),
        };
    }
    match compile_typed(&parsed.module, &typed) {
        Ok(module) => CompileOutput {
            module: Some(module),
            diagnostics,
            globals: typed.env(),
        },
        Err(error) => {
            diagnostics.push(error);
            CompileOutput {
                module: Option::None,
                diagnostics,
                globals: env.clone(),
            }
        }
    }
}

/// Compiles a parsed module.
pub fn compile_module(module: &Module) -> Result<ModuleBytecode, Diagnostic> {
    let typed = check_module_in(module, &TypeEnv::default());
    if typed.diagnostics.has_errors() {
        return Err(typed
            .diagnostics
            .diagnostics()
            .first()
            .cloned()
            .unwrap_or_else(|| {
                Diagnostic::error(
                    rsl_diagnostics::ErrorCode::TypeError,
                    "type check failed",
                    module.span,
                )
            }));
    }
    compile_typed(module, &typed)
}

fn compile_typed(module: &Module, typed: &TypedModule) -> Result<ModuleBytecode, Diagnostic> {
    let mut compiler = Compiler::new(typed.clone());
    compiler.compile_module(module)?;
    Ok(compiler.finish())
}

struct Compiler {
    typed: TypedModule,
    functions: Vec<Chunk>,
    function_index: HashMap<String, u16>,
    classes: Vec<ClassDesc>,
}

struct LoopCtx {
    start: usize,
    is_for: bool,
    breaks: Vec<usize>,
}

struct FnCompiler<'a> {
    chunk: Chunk,
    locals: HashMap<String, u16>,
    local_types: HashMap<String, Type>,
    is_function: bool,
    loops: Vec<LoopCtx>,
    typed: &'a TypedModule,
    return_type: Type,
    functions: HashMap<String, u16>,
}

impl Compiler {
    fn new(typed: TypedModule) -> Self {
        Self {
            typed,
            functions: Vec::new(),
            function_index: HashMap::new(),
            classes: Vec::new(),
        }
    }

    fn compile_module(&mut self, module: &Module) -> Result<(), Diagnostic> {
        self.collect_defs(&module.body);
        self.compile_defs(&module.body)?;
        let mut main = FnCompiler::new("<module>", true, &self.typed, Type::Any);
        main.functions.clone_from(&self.function_index);
        for stmt in &module.body {
            match &stmt.kind {
                StmtKind::Function(function) => {
                    self.emit_function_binding(&mut main, &function.name, function.span);
                }
                StmtKind::Class(class) => {
                    self.emit_class_binding(&mut main, class);
                }
                _ => main.compile_stmt(stmt, &self.function_index)?,
            }
        }
        let none_index = main.chunk.add_constant(Constant::None);
        main.chunk.emit(Op::Constant(none_index), module.span);
        main.chunk.emit(Op::Return, module.span);
        peephole(&mut main.chunk);
        self.functions.insert(0, main.chunk);
        Ok(())
    }

    fn collect_defs(&mut self, body: &[Stmt]) {
        for stmt in body {
            match &stmt.kind {
                StmtKind::Function(function) => {
                    let index = u16::try_from(self.functions.len()).unwrap_or(u16::MAX);
                    self.function_index.insert(function.name.clone(), index);
                    self.functions.push(Chunk::new(&function.name));
                }
                StmtKind::Class(class) => {
                    let mut methods = Vec::new();
                    for item in &class.body {
                        if let StmtKind::Function(function) = &item.kind {
                            let qualified = format!("{}.{}", class.name, function.name);
                            let index = u16::try_from(self.functions.len()).unwrap_or(u16::MAX);
                            self.function_index.insert(qualified, index);
                            self.functions.push(Chunk::new(&function.name));
                            methods.push((function.name.clone(), index));
                        }
                    }
                    self.classes.push(ClassDesc {
                        name: class.name.clone(),
                        bases: class.bases.clone(),
                        methods,
                    });
                }
                _ => {}
            }
        }
    }

    fn compile_defs(&mut self, body: &[Stmt]) -> Result<(), Diagnostic> {
        for stmt in body {
            match &stmt.kind {
                StmtKind::Function(function) => self.compile_function(function, &function.name)?,
                StmtKind::Class(class) => {
                    for item in &class.body {
                        if let StmtKind::Function(function) = &item.kind {
                            let qualified = format!("{}.{}", class.name, function.name);
                            self.compile_function(function, &qualified)?;
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn emit_function_binding(&self, main: &mut FnCompiler<'_>, name: &str, span: Span) {
        let name_index = main.chunk.add_name(name);
        let fn_index = *self.function_index.get(name).unwrap_or(&0);
        let const_index = main.chunk.add_constant(Constant::Function(fn_index));
        main.chunk.emit(Op::Constant(const_index), span);
        main.chunk.emit(Op::StoreGlobal(name_index), span);
    }

    fn emit_class_binding(&self, main: &mut FnCompiler<'_>, class: &ClassDef) {
        let class_index = self
            .classes
            .iter()
            .position(|desc| desc.name == class.name)
            .and_then(|index| u16::try_from(index).ok())
            .unwrap_or(u16::MAX);
        main.chunk.emit(Op::MakeClass(class_index), class.span);
        let name_index = main.chunk.add_name(&class.name);
        main.chunk.emit(Op::StoreGlobal(name_index), class.span);
    }

    fn compile_function(&mut self, function: &FunctionDef, key: &str) -> Result<(), Diagnostic> {
        let signature = self.typed.signature(key).cloned();
        let return_type = signature
            .as_ref()
            .map_or(Type::Any, |sig| sig.return_type.clone());
        let mut compiler = FnCompiler::new(&function.name, true, &self.typed, return_type.clone());
        compiler.functions.clone_from(&self.function_index);
        compiler.chunk.arity = u8::try_from(function.params.len()).unwrap_or(u8::MAX);
        for (index, param) in function.params.iter().enumerate() {
            compiler.add_local(&param.name);
            let ty = signature
                .as_ref()
                .and_then(|sig| sig.params.get(index).cloned())
                .unwrap_or(Type::Any);
            compiler.local_types.insert(param.name.clone(), ty.clone());
            compiler.chunk.param_types.push(type_to_tag(&ty));
        }
        compiler.chunk.return_type = type_to_tag(&return_type);
        compiler.chunk.is_async = function.is_async;
        for stmt in &function.body {
            compiler.compile_stmt(stmt, &self.function_index)?;
        }
        let none_index = compiler.chunk.add_constant(Constant::None);
        compiler.chunk.emit(Op::Constant(none_index), function.span);
        compiler.emit_return_cast(function.span, &Type::None);
        compiler.chunk.emit(Op::Return, function.span);
        if let Some(index) = self.function_index.get(key) {
            peephole(&mut compiler.chunk);
            self.functions[*index as usize] = compiler.chunk;
        }
        Ok(())
    }

    fn finish(self) -> ModuleBytecode {
        let mut functions = self.functions;
        let main = functions.remove(0);
        let mut exports: Vec<(String, String)> = self
            .typed
            .globals
            .iter()
            .map(|(name, binding)| (name.clone(), binding.ty.name().to_string()))
            .collect();
        exports.sort_by(|left, right| left.0.cmp(&right.0));
        ModuleBytecode {
            main,
            functions,
            classes: self.classes,
            exports,
        }
    }
}

impl<'a> FnCompiler<'a> {
    fn new(name: &str, is_function: bool, typed: &'a TypedModule, return_type: Type) -> Self {
        Self {
            chunk: Chunk::new(name),
            locals: HashMap::new(),
            local_types: HashMap::new(),
            is_function,
            loops: Vec::new(),
            typed,
            return_type,
            functions: HashMap::new(),
        }
    }

    fn compile_stmt(
        &mut self,
        stmt: &Stmt,
        functions: &HashMap<String, u16>,
    ) -> Result<(), Diagnostic> {
        match &stmt.kind {
            StmtKind::Expr(expr) => {
                self.compile_expr(expr)?;
                self.chunk.emit(Op::Pop, stmt.span);
            }
            StmtKind::Assign {
                name,
                annotation,
                value,
            } => {
                self.compile_expr(value)?;
                let expected = self.assign_type(name, annotation.as_ref());
                self.emit_cast_if_needed(value.span, &expected, stmt.span);
                self.store_name(name, stmt.span);
                self.remember_binding(name, expected, annotation.is_some());
            }
            StmtKind::Function(_) | StmtKind::Class(_) | StmtKind::Pass => {}
            StmtKind::AssignAttr {
                target,
                name,
                value,
            } => {
                self.compile_expr(target)?;
                self.compile_expr(value)?;
                let index = self.chunk.add_name(name);
                self.chunk.emit(Op::SetAttr(index), stmt.span);
            }
            StmtKind::AssignIndex {
                target,
                index,
                value,
            } => {
                self.compile_expr(target)?;
                self.compile_expr(index)?;
                self.compile_expr(value)?;
                self.chunk.emit(Op::SetIndex, stmt.span);
            }
            StmtKind::Break => self.compile_break(stmt.span)?,
            StmtKind::Continue => self.compile_continue(stmt.span)?,
            StmtKind::Const {
                name,
                annotation,
                value,
            } => {
                self.compile_expr(value)?;
                let expected = self.assign_type(name, annotation.as_ref());
                self.emit_cast_if_needed(value.span, &expected, stmt.span);
                self.store_const(name, stmt.span);
                self.remember_binding(name, expected, annotation.is_some());
            }
            StmtKind::Try {
                body,
                handlers,
                finally_body,
            } => self.compile_try(body, handlers, finally_body, stmt.span, functions)?,
            StmtKind::Raise(value) => {
                if let Some(value) = value {
                    self.compile_expr(value)?;
                } else {
                    let index = self.chunk.add_constant(Constant::None);
                    self.chunk.emit(Op::Constant(index), stmt.span);
                }
                self.chunk.emit(Op::Raise, stmt.span);
            }
            StmtKind::Import { module, alias } => {
                let module_index = self.chunk.add_name(module);
                self.chunk.emit(Op::Import(module_index), stmt.span);
                let binding = alias
                    .as_deref()
                    .unwrap_or_else(|| module.rsplit('.').next().unwrap_or(module));
                self.store_name(binding, stmt.span);
            }
            StmtKind::ImportFrom { module, names } => {
                let module_index = self.chunk.add_name(module);
                for (name, alias) in names {
                    let name_index = self.chunk.add_name(name);
                    self.chunk
                        .emit(Op::ImportFrom(module_index, name_index), stmt.span);
                    let binding = alias.as_deref().unwrap_or(name);
                    self.store_name(binding, stmt.span);
                }
            }
            StmtKind::Return(value) => {
                let actual = if let Some(value) = value {
                    self.compile_expr(value)?;
                    self.typed.expr_type(value.span)
                } else {
                    let index = self.chunk.add_constant(Constant::None);
                    self.chunk.emit(Op::Constant(index), stmt.span);
                    Type::None
                };
                self.emit_return_cast(stmt.span, &actual);
                self.chunk.emit(Op::Return, stmt.span);
            }
            StmtKind::If {
                condition,
                then_body,
                elifs,
                else_body,
            } => self.compile_if(condition, then_body, elifs, else_body, stmt.span, functions)?,
            StmtKind::While { condition, body } => {
                self.compile_while(condition, body, stmt.span, functions)?;
            }
            StmtKind::For { name, iter, body } => {
                self.compile_for(name, iter, body, stmt.span, functions)?;
            }
        }
        Ok(())
    }

    fn compile_if(
        &mut self,
        condition: &Expr,
        then_body: &[Stmt],
        elifs: &[(Expr, Vec<Stmt>)],
        else_body: &[Stmt],
        span: Span,
        functions: &HashMap<String, u16>,
    ) -> Result<(), Diagnostic> {
        self.compile_expr(condition)?;
        let mut end_jumps = Vec::new();
        let mut next_jump = self.emit_jump(Op::PopJumpIfFalse(0), span);
        self.compile_body(then_body, functions)?;
        end_jumps.push(self.emit_jump(Op::Jump(0), span));
        self.patch_jump(next_jump);

        for (elif_cond, elif_body) in elifs {
            self.compile_expr(elif_cond)?;
            next_jump = self.emit_jump(Op::PopJumpIfFalse(0), elif_cond.span);
            self.compile_body(elif_body, functions)?;
            end_jumps.push(self.emit_jump(Op::Jump(0), elif_cond.span));
            self.patch_jump(next_jump);
        }
        self.compile_body(else_body, functions)?;
        for jump in end_jumps {
            self.patch_jump(jump);
        }
        Ok(())
    }

    fn compile_while(
        &mut self,
        condition: &Expr,
        body: &[Stmt],
        span: Span,
        functions: &HashMap<String, u16>,
    ) -> Result<(), Diagnostic> {
        let loop_start = self.chunk.code.len();
        self.loops.push(LoopCtx {
            start: loop_start,
            is_for: false,
            breaks: Vec::new(),
        });
        self.compile_expr(condition)?;
        let exit = self.emit_jump(Op::PopJumpIfFalse(0), span);
        self.compile_body(body, functions)?;
        self.emit_loop(loop_start, span);
        self.patch_jump(exit);
        self.finish_loop(exit);
        Ok(())
    }

    fn compile_for(
        &mut self,
        name: &str,
        iter: &Expr,
        body: &[Stmt],
        span: Span,
        functions: &HashMap<String, u16>,
    ) -> Result<(), Diagnostic> {
        self.compile_expr(iter)?;
        self.chunk.emit(Op::GetIter, iter.span);
        let loop_start = self.chunk.code.len();
        self.loops.push(LoopCtx {
            start: loop_start,
            is_for: true,
            breaks: Vec::new(),
        });
        let exit = self.emit_jump(Op::ForIter(0), span);
        self.store_name(name, span);
        self.remember_binding(name, Type::Any, false);
        self.compile_body(body, functions)?;
        self.emit_loop(loop_start, span);
        self.patch_jump(exit);
        self.chunk.emit(Op::Pop, span);
        self.finish_loop(exit);
        Ok(())
    }

    fn compile_break(&mut self, span: Span) -> Result<(), Diagnostic> {
        if self.loops.is_empty() {
            return Err(Diagnostic::error(
                rsl_diagnostics::ErrorCode::UnexpectedToken,
                "`break` outside loop",
                span,
            ));
        }
        if self.loops.last().is_some_and(|ctx| ctx.is_for) {
            self.chunk.emit(Op::Pop, span);
        }
        let jump = self.emit_jump(Op::Jump(0), span);
        if let Some(ctx) = self.loops.last_mut() {
            ctx.breaks.push(jump);
        }
        Ok(())
    }

    fn compile_continue(&mut self, span: Span) -> Result<(), Diagnostic> {
        let Some(start) = self.loops.last().map(|ctx| ctx.start) else {
            return Err(Diagnostic::error(
                rsl_diagnostics::ErrorCode::UnexpectedToken,
                "`continue` outside loop",
                span,
            ));
        };
        self.emit_loop(start, span);
        Ok(())
    }

    fn finish_loop(&mut self, _exit: usize) {
        if let Some(ctx) = self.loops.pop() {
            for jump in ctx.breaks {
                self.patch_jump(jump);
            }
        }
    }

    fn compile_body(
        &mut self,
        body: &[Stmt],
        functions: &HashMap<String, u16>,
    ) -> Result<(), Diagnostic> {
        for stmt in body {
            self.compile_stmt(stmt, functions)?;
        }
        Ok(())
    }

    fn compile_expr(&mut self, expr: &Expr) -> Result<(), Diagnostic> {
        match &expr.kind {
            ExprKind::Int(value) => {
                let index = self.chunk.add_constant(Constant::Int(*value));
                self.chunk.emit(Op::Constant(index), expr.span);
            }
            ExprKind::Float(value) => {
                let index = self.chunk.add_constant(Constant::Float(*value));
                self.chunk.emit(Op::Constant(index), expr.span);
            }
            ExprKind::String(value) => {
                let index = self.chunk.add_constant(Constant::String(value.clone()));
                self.chunk.emit(Op::Constant(index), expr.span);
            }
            ExprKind::Bool(value) => {
                let index = self.chunk.add_constant(Constant::Bool(*value));
                self.chunk.emit(Op::Constant(index), expr.span);
            }
            ExprKind::None => {
                let index = self.chunk.add_constant(Constant::None);
                self.chunk.emit(Op::Constant(index), expr.span);
            }
            ExprKind::Name(name) => self.load_name(name, expr.span),
            ExprKind::Dict(pairs) => {
                for (key, value) in pairs {
                    self.compile_expr(key)?;
                    self.compile_expr(value)?;
                }
                let count = u16::try_from(pairs.len()).unwrap_or(u16::MAX);
                self.chunk.emit(Op::MakeDict(count), expr.span);
            }
            ExprKind::List(items) => {
                for item in items {
                    self.compile_expr(item)?;
                }
                let count = u16::try_from(items.len()).unwrap_or(u16::MAX);
                self.chunk.emit(Op::MakeList(count), expr.span);
            }
            ExprKind::Unary { op, expr: inner } => {
                self.compile_expr(inner)?;
                let opcode = match op {
                    UnaryOp::Plus => Op::Plus,
                    UnaryOp::Minus => Op::Neg,
                    UnaryOp::Not => Op::Not,
                };
                self.chunk.emit(opcode, expr.span);
            }
            ExprKind::Binary { left, op, right } => {
                self.compile_expr(left)?;
                self.compile_expr(right)?;
                self.chunk.emit(binary_op(*op), expr.span);
            }
            ExprKind::Logical { left, op, right } => {
                self.compile_expr(left)?;
                let jump = match op {
                    LogicalOp::And => self.emit_jump(Op::JumpIfFalse(0), expr.span),
                    LogicalOp::Or => self.emit_jump(Op::JumpIfTrue(0), expr.span),
                };
                self.chunk.emit(Op::Pop, expr.span);
                self.compile_expr(right)?;
                self.patch_jump(jump);
            }
            ExprKind::Call { callee, args } => self.compile_call(callee, args, expr.span)?,
            ExprKind::Index { target, index } => {
                self.compile_expr(target)?;
                self.compile_expr(index)?;
                self.chunk.emit(Op::Index, expr.span);
            }
            ExprKind::Attr { target, name } => {
                self.compile_expr(target)?;
                let index = self.chunk.add_name(name);
                self.chunk.emit(Op::GetAttr(index), expr.span);
            }
            ExprKind::Await(inner) => {
                if !self.chunk.is_async {
                    return Err(Diagnostic::error(
                        rsl_diagnostics::ErrorCode::TypeError,
                        "`await` is only allowed inside `async def`",
                        expr.span,
                    ));
                }
                self.compile_expr(inner)?;
                self.chunk.emit(Op::Await, expr.span);
            }
        }
        Ok(())
    }

    fn compile_call(&mut self, callee: &Expr, args: &[Expr], span: Span) -> Result<(), Diagnostic> {
        let signature = self.call_signature(callee);
        if let ExprKind::Attr { target, name } = &callee.kind {
            self.compile_expr(target)?;
            let name_index = self.chunk.add_name(name);
            self.chunk.emit(Op::GetAttr(name_index), callee.span);
        } else {
            self.compile_expr(callee)?;
        }
        for (index, arg) in args.iter().enumerate() {
            self.compile_expr(arg)?;
            if let Some(sig) = &signature {
                let param_index = if matches!(callee.kind, ExprKind::Attr { .. }) {
                    index + 1
                } else {
                    index
                };
                if let Some(expected) = sig.params.get(param_index) {
                    self.emit_cast_if_needed(arg.span, expected, arg.span);
                }
            }
        }
        let argc = u8::try_from(args.len()).unwrap_or(u8::MAX);
        self.chunk.emit(Op::Call(argc), span);
        Ok(())
    }

    fn call_signature(&self, callee: &Expr) -> Option<rsl_types::FunctionSig> {
        match &callee.kind {
            ExprKind::Name(name) => self.typed.signature(name).cloned(),
            ExprKind::Attr { target, name } => {
                if let Type::Class(class_name) = self.typed.expr_type(target.span) {
                    self.typed
                        .signature(&format!("{class_name}.{name}"))
                        .cloned()
                } else {
                    Option::None
                }
            }
            _ => Option::None,
        }
    }

    fn load_name(&mut self, name: &str, span: Span) {
        if self.is_function
            && let Some(slot) = self.locals.get(name).copied()
        {
            self.chunk.emit(Op::LoadLocal(slot), span);
            return;
        }
        if let Some(index) = self.functions.get(name).copied() {
            let constant = self.chunk.add_constant(Constant::Function(index));
            self.chunk.emit(Op::Constant(constant), span);
            return;
        }
        let index = self.chunk.add_name(name);
        self.chunk.emit(Op::LoadGlobal(index), span);
    }

    fn store_const(&mut self, name: &str, span: Span) {
        if self.is_function {
            let slot = self
                .locals
                .get(name)
                .copied()
                .unwrap_or_else(|| self.add_local(name));
            self.chunk.emit(Op::StoreConstLocal(slot), span);
            return;
        }
        let index = self.chunk.add_name(name);
        self.chunk.emit(Op::StoreConst(index), span);
    }

    fn compile_try(
        &mut self,
        body: &[Stmt],
        handlers: &[ExceptHandler],
        finally_body: &[Stmt],
        span: Span,
        functions: &HashMap<String, u16>,
    ) -> Result<(), Diagnostic> {
        let handler_jump = self.emit_jump(Op::PushHandler(0), span);
        self.compile_body(body, functions)?;
        self.chunk.emit(Op::PopHandler, span);
        let success_jump = self.emit_jump(Op::Jump(0), span);
        self.patch_jump(handler_jump);

        if handlers.is_empty() {
            self.compile_body(finally_body, functions)?;
            self.chunk.emit(Op::Raise, span);
            self.patch_jump(success_jump);
            self.compile_body(finally_body, functions)?;
            return Ok(());
        }

        let mut matched_jumps = Vec::new();
        for handler in handlers {
            let skip = if let Some(type_name) = &handler.type_name {
                self.chunk.emit(Op::Dup, handler.span);
                let name_index = self.chunk.add_name(type_name);
                self.chunk.emit(Op::LoadGlobal(name_index), handler.span);
                self.chunk.emit(Op::MatchExcept, handler.span);
                Some(self.emit_jump(Op::PopJumpIfFalse(0), handler.span))
            } else {
                Option::None
            };
            if let Some(alias) = &handler.alias {
                self.store_name(alias, handler.span);
                self.remember_binding(alias, Type::Any, false);
            } else {
                self.chunk.emit(Op::Pop, handler.span);
            }
            self.compile_body(&handler.body, functions)?;
            matched_jumps.push(self.emit_jump(Op::Jump(0), handler.span));
            if let Some(skip) = skip {
                self.patch_jump(skip);
            }
        }
        let unmatched_jump = if finally_body.is_empty() {
            self.chunk.emit(Op::Raise, span);
            Option::None
        } else {
            Some(self.emit_jump(Op::Jump(0), span))
        };

        self.patch_jump(success_jump);
        for jump in matched_jumps {
            self.patch_jump(jump);
        }
        if !finally_body.is_empty() {
            self.compile_body(finally_body, functions)?;
        }
        if let Some(unmatched_jump) = unmatched_jump {
            let end_jump = self.emit_jump(Op::Jump(0), span);
            self.patch_jump(unmatched_jump);
            self.compile_body(finally_body, functions)?;
            self.chunk.emit(Op::Raise, span);
            self.patch_jump(end_jump);
        }
        Ok(())
    }

    fn store_name(&mut self, name: &str, span: Span) {
        if self.is_function {
            let slot = self
                .locals
                .get(name)
                .copied()
                .unwrap_or_else(|| self.add_local(name));
            self.chunk.emit(Op::StoreLocal(slot), span);
            return;
        }
        let index = self.chunk.add_name(name);
        self.chunk.emit(Op::StoreGlobal(index), span);
    }

    fn assign_type(&self, name: &str, annotation: Option<&rsl_ast::TypeExpr>) -> Type {
        if let Some(annotation) = annotation {
            return Type::from_name(&annotation.name)
                .or_else(|| {
                    self.typed
                        .classes
                        .contains(&annotation.name)
                        .then(|| Type::Class(annotation.name.clone()))
                })
                .unwrap_or(Type::Any);
        }
        if self.is_function
            && let Some(ty) = self.local_types.get(name)
        {
            return ty.clone();
        }
        self.typed
            .globals
            .get(name)
            .filter(|binding| binding.annotated)
            .map_or(Type::Any, |binding| binding.ty.clone())
    }

    fn remember_binding(&mut self, name: &str, ty: Type, annotated: bool) {
        if self.is_function {
            let stored = if annotated
                || self
                    .local_types
                    .get(name)
                    .is_some_and(|current| !current.is_any())
            {
                ty
            } else {
                Type::Any
            };
            self.local_types.insert(name.to_string(), stored);
        }
    }

    fn emit_cast_if_needed(&mut self, value_span: Span, expected: &Type, span: Span) {
        let actual = self.typed.expr_type(value_span);
        if matches!(flow(expected, &actual), Flow::Cast)
            && let Some(tag) = type_to_tag(expected)
        {
            self.chunk.emit(Op::Cast(tag), span);
        }
    }

    fn emit_return_cast(&mut self, span: Span, actual: &Type) {
        if matches!(flow(&self.return_type, actual), Flow::Cast)
            && let Some(tag) = type_to_tag(&self.return_type)
        {
            self.chunk.emit(Op::Cast(tag), span);
        }
    }

    fn add_local(&mut self, name: &str) -> u16 {
        let slot = u16::try_from(self.chunk.locals.len()).unwrap_or(u16::MAX);
        self.chunk.locals.push(name.to_string());
        self.locals.insert(name.to_string(), slot);
        slot
    }

    fn emit_jump(&mut self, op: Op, span: Span) -> usize {
        let index = self.chunk.code.len();
        self.chunk.emit(op, span);
        index
    }

    fn patch_jump(&mut self, index: usize) {
        let offset = self.chunk.code.len().saturating_sub(index + 1);
        let offset = u16::try_from(offset).unwrap_or(u16::MAX);
        if let Some(instr) = self.chunk.code.get_mut(index) {
            instr.op = match instr.op {
                Op::Jump(_) => Op::Jump(offset),
                Op::JumpIfFalse(_) => Op::JumpIfFalse(offset),
                Op::JumpIfTrue(_) => Op::JumpIfTrue(offset),
                Op::PopJumpIfFalse(_) => Op::PopJumpIfFalse(offset),
                Op::ForIter(_) => Op::ForIter(offset),
                Op::PushHandler(_) => Op::PushHandler(offset),
                ref other => other.clone(),
            };
        }
    }

    fn emit_loop(&mut self, target: usize, span: Span) {
        let target = u16::try_from(target).unwrap_or(u16::MAX);
        self.chunk.emit(Op::Loop(target), span);
    }
}

fn peephole(chunk: &mut Chunk) {
    let old = chunk.code.clone();
    let mut fused = Vec::with_capacity(old.len());
    let mut origins = Vec::with_capacity(old.len());
    let mut map = vec![0usize; old.len() + 1];
    let mut index = 0;
    while index < old.len() {
        let fused_ip = fused.len();
        map[index] = fused_ip;
        if let Some((op, consumed)) = fuse_at(chunk, &old, index) {
            fused.push(rsl_bytecode::Instr {
                op,
                span: old[index].span,
            });
            origins.push(index);
            for skip in 1..consumed {
                map[index + skip] = fused_ip;
            }
            index += consumed;
        } else {
            fused.push(old[index].clone());
            origins.push(index);
            index += 1;
        }
    }
    map[old.len()] = fused.len();
    for (new_ip, instr) in fused.iter_mut().enumerate() {
        instr.op = remap_jump(&instr.op, new_ip, origins[new_ip], &map);
    }
    chunk.code = fused;
}

fn fuse_at(chunk: &Chunk, code: &[rsl_bytecode::Instr], index: usize) -> Option<(Op, usize)> {
    let op = |offset: usize| code.get(index + offset).map(|instr| &instr.op);
    match (op(0), op(1), op(2), op(3)) {
        (
            Some(Op::LoadLocal(left)),
            Some(Op::LoadLocal(right)),
            Some(Op::Add),
            Some(Op::StoreLocal(dst)),
        ) => Some((Op::AddLocalLocalStore(*dst, *left, *right), 4)),
        (
            Some(Op::LoadLocal(src)),
            Some(Op::Constant(constant)),
            Some(Op::Add),
            Some(Op::StoreLocal(dst)),
        ) if matches!(
            chunk.constants.get(*constant as usize),
            Some(Constant::Int(_))
        ) =>
        {
            Some((Op::AddLocalConstStore(*dst, *src, *constant), 4))
        }
        (Some(Op::LoadLocal(slot)), Some(Op::Constant(constant)), Some(Op::Lt), _)
            if matches!(
                chunk.constants.get(*constant as usize),
                Some(Constant::Int(_))
            ) =>
        {
            Some((Op::LtLocalConst(*slot, *constant), 3))
        }
        (Some(Op::LoadLocal(slot)), Some(Op::Constant(constant)), Some(Op::LtEq), _)
            if matches!(
                chunk.constants.get(*constant as usize),
                Some(Constant::Int(_))
            ) =>
        {
            Some((Op::LeLocalConst(*slot, *constant), 3))
        }
        (Some(Op::LoadLocal(slot)), Some(Op::Constant(constant)), Some(Op::Sub), _)
            if matches!(
                chunk.constants.get(*constant as usize),
                Some(Constant::Int(_))
            ) =>
        {
            Some((Op::SubLocalConst(*slot, *constant), 3))
        }
        (
            Some(Op::Constant(constant)),
            Some(Op::LoadLocal(left)),
            Some(Op::LoadLocal(right)),
            Some(Op::Call(2)),
        ) if matches!(
            chunk.constants.get(*constant as usize),
            Some(Constant::Function(_))
        ) && matches!(op(4), Some(Op::StoreLocal(_))) =>
        {
            let Some(Op::StoreLocal(dst)) = op(4) else {
                return Option::None;
            };
            Some((Op::CallInt2Store(*dst, *constant, *left, *right), 5))
        }
        _ => Option::None,
    }
}

fn remap_jump(op: &Op, new_ip: usize, old_ip: usize, map: &[usize]) -> Op {
    let rel = |offset: u16| {
        let old_target = old_ip + 1 + offset as usize;
        let new_target = map.get(old_target).copied().unwrap_or(old_target);
        u16::try_from(new_target.saturating_sub(new_ip + 1)).unwrap_or(u16::MAX)
    };
    match op {
        Op::Jump(offset) => Op::Jump(rel(*offset)),
        Op::JumpIfFalse(offset) => Op::JumpIfFalse(rel(*offset)),
        Op::JumpIfTrue(offset) => Op::JumpIfTrue(rel(*offset)),
        Op::PopJumpIfFalse(offset) => Op::PopJumpIfFalse(rel(*offset)),
        Op::ForIter(offset) => Op::ForIter(rel(*offset)),
        Op::PushHandler(offset) => Op::PushHandler(rel(*offset)),
        Op::Loop(target) => {
            let new_target = map
                .get(*target as usize)
                .copied()
                .unwrap_or(*target as usize);
            Op::Loop(u16::try_from(new_target).unwrap_or(u16::MAX))
        }
        other => other.clone(),
    }
}

fn type_to_tag(ty: &Type) -> Option<TypeTag> {
    match ty {
        Type::Any => Option::None,
        Type::Int => Some(TypeTag::Int),
        Type::Float => Some(TypeTag::Float),
        Type::Str => Some(TypeTag::Str),
        Type::Bool => Some(TypeTag::Bool),
        Type::None => Some(TypeTag::None),
        Type::List => Some(TypeTag::List),
        Type::Dict => Some(TypeTag::Dict),
        Type::Class(name) => Some(TypeTag::Class(name.clone())),
    }
}

const fn binary_op(op: BinaryOp) -> Op {
    match op {
        BinaryOp::Add => Op::Add,
        BinaryOp::Sub => Op::Sub,
        BinaryOp::Mul => Op::Mul,
        BinaryOp::Div => Op::Div,
        BinaryOp::FloorDiv => Op::FloorDiv,
        BinaryOp::Mod => Op::Mod,
        BinaryOp::Eq => Op::Eq,
        BinaryOp::NotEq => Op::NotEq,
        BinaryOp::Lt => Op::Lt,
        BinaryOp::LtEq => Op::LtEq,
        BinaryOp::Gt => Op::Gt,
        BinaryOp::GtEq => Op::GtEq,
        BinaryOp::In => Op::Contains,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rsl_bytecode::disassemble_module;

    #[test]
    fn compiles_add_function() {
        let source = "def add(a: int, b: int) -> int:\n    return a + b\nprint(add(1, 2))\n";
        let output = compile_source(source);
        assert!(output.diagnostics.diagnostics().is_empty());
        let module = output.module.unwrap_or_else(|| panic!("compiled module"));
        insta::assert_snapshot!(disassemble_module(&module));
    }

    #[test]
    fn inserts_cast_only_on_dynamic_boundary() {
        let proven = compile_source("n: int = 1\nn = n + 1\nprint(n)\n");
        let proven_module = proven.module.unwrap_or_else(|| panic!("compiled module"));
        let proven_text = disassemble_module(&proven_module);
        assert!(!proven_text.contains("CAST"));

        let boundary = compile_source("x = 1\nn: int = x\nprint(n)\n");
        let boundary_module = boundary.module.unwrap_or_else(|| panic!("compiled module"));
        let boundary_text = disassemble_module(&boundary_module);
        assert!(boundary_text.contains("CAST int"));
    }
}
