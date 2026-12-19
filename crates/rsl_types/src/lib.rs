//! Gradual type checker that emits a typed module for compilation.

use std::collections::{HashMap, HashSet};

use rsl_ast::{Expr, ExprKind, FunctionDef, Module, Stmt, StmtKind, TypeExpr};
use rsl_diagnostics::{Diagnostic, DiagnosticBag, ErrorCode, Span};
use rsl_parser::parse;

/// Language type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Type {
    /// Dynamic / unknown.
    Any,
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
    /// List of unknown elements.
    List,
    /// Dict of unknown keys and values.
    Dict,
    /// Instance of a class.
    Class(String),
}

impl Type {
    /// Parses a builtin type annotation name.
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

    /// Parses a stored type name, including class names.
    #[must_use]
    pub fn from_stored_name(name: &str) -> Self {
        Self::from_name(name).unwrap_or_else(|| {
            if name == "Any" {
                Self::Any
            } else {
                Self::Class(name.to_string())
            }
        })
    }

    /// Display name.
    #[must_use]
    pub fn name(&self) -> &str {
        match self {
            Self::Any => "Any",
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

    /// Returns true when this type still needs a runtime representation check.
    #[must_use]
    pub const fn is_any(&self) -> bool {
        matches!(self, Self::Any)
    }
}

/// How a value may flow into an expected type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flow {
    /// Types already match, or the destination is dynamic.
    Ok,
    /// Destination is typed and the value is `Any`.
    Cast,
    /// Concrete types disagree.
    Error,
}

/// Classifies a value flow into an expected type.
#[must_use]
pub fn flow(expected: &Type, actual: &Type) -> Flow {
    if expected == actual || expected.is_any() {
        Flow::Ok
    } else if actual.is_any() {
        Flow::Cast
    } else {
        Flow::Error
    }
}

/// Returns true if `actual` can flow into `expected` without a static error.
#[must_use]
pub fn compatible(expected: &Type, actual: &Type) -> bool {
    !matches!(flow(expected, actual), Flow::Error)
}

/// Binding in a type environment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Binding {
    /// Bound type.
    pub ty: Type,
    /// Whether the name has a strict annotation.
    pub annotated: bool,
    /// Whether the name is constant.
    pub constant: bool,
}

/// Function signature known to the checker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FunctionSig {
    /// Parameter types, aligned with the definition.
    pub params: Vec<Type>,
    /// Return type. Unannotated functions return `Any`.
    pub return_type: Type,
}

/// Persistent names visible to a later check or compile.
#[derive(Clone, Debug, Default)]
pub struct TypeEnv {
    /// Global bindings.
    pub globals: HashMap<String, Binding>,
    /// Top-level function signatures.
    pub functions: HashMap<String, FunctionSig>,
    /// Known class names.
    pub classes: HashSet<String>,
    /// Method signatures keyed by `Class.method`.
    pub methods: HashMap<String, FunctionSig>,
}

/// Type-check output.
#[derive(Clone, Debug)]
pub struct CheckOutput {
    /// Diagnostics produced by the checker.
    pub diagnostics: DiagnosticBag,
}

/// Typed module consumed by the compiler.
#[derive(Clone, Debug)]
pub struct TypedModule {
    /// Diagnostics produced by the checker.
    pub diagnostics: DiagnosticBag,
    /// Inferred type of each expression span.
    pub expr_types: HashMap<Span, Type>,
    /// Global bindings after checking this module.
    pub globals: HashMap<String, Binding>,
    /// Function signatures, including methods keyed by `Class.method`.
    pub functions: HashMap<String, FunctionSig>,
    /// Known class names.
    pub classes: HashSet<String>,
}

impl TypedModule {
    /// Returns the inferred type of an expression.
    #[must_use]
    pub fn expr_type(&self, span: Span) -> Type {
        self.expr_types.get(&span).cloned().unwrap_or(Type::Any)
    }

    /// Returns a function or method signature.
    #[must_use]
    pub fn signature(&self, name: &str) -> Option<&FunctionSig> {
        self.functions.get(name)
    }

    /// Builds a session environment from this module.
    #[must_use]
    pub fn env(&self) -> TypeEnv {
        TypeEnv {
            globals: self.globals.clone(),
            functions: self
                .functions
                .iter()
                .filter(|(name, _)| !name.contains('.'))
                .map(|(name, sig)| (name.clone(), sig.clone()))
                .collect(),
            classes: self.classes.clone(),
            methods: self
                .functions
                .iter()
                .filter(|(name, _)| name.contains('.'))
                .map(|(name, sig)| (name.clone(), sig.clone()))
                .collect(),
        }
    }
}

/// Parses and type-checks source.
#[must_use]
pub fn check_source(source: &str) -> CheckOutput {
    let typed = typecheck_source(source, &TypeEnv::default());
    CheckOutput {
        diagnostics: typed.diagnostics,
    }
}

/// Parses, type-checks, and returns a typed module.
#[must_use]
pub fn typecheck_source(source: &str, env: &TypeEnv) -> TypedModule {
    let parsed = parse(source);
    let mut diagnostics = parsed.diagnostics;
    if diagnostics.has_errors() {
        return TypedModule {
            diagnostics,
            expr_types: HashMap::new(),
            globals: env.globals.clone(),
            functions: HashMap::new(),
            classes: env.classes.clone(),
        };
    }
    let mut typed = check_module_in(&parsed.module, env);
    for diagnostic in typed.diagnostics.into_diagnostics() {
        diagnostics.push(diagnostic);
    }
    typed.diagnostics = diagnostics;
    typed
}

/// Type-checks an already parsed module.
#[must_use]
pub fn check_module(module: &Module) -> CheckOutput {
    let typed = check_module_in(module, &TypeEnv::default());
    CheckOutput {
        diagnostics: typed.diagnostics,
    }
}

/// Type-checks a parsed module against a persistent environment.
#[must_use]
pub fn check_module_in(module: &Module, env: &TypeEnv) -> TypedModule {
    let mut checker = Checker::new(env);
    checker.check_module(module);
    checker.finish()
}

struct Checker {
    scopes: Vec<HashMap<String, Binding>>,
    functions: HashMap<String, FunctionSig>,
    classes: HashSet<String>,
    current_return: Option<Type>,
    current_class: Option<String>,
    in_async: bool,
    expr_types: HashMap<Span, Type>,
    diagnostics: DiagnosticBag,
}

impl Checker {
    fn new(env: &TypeEnv) -> Self {
        let mut functions = env.functions.clone();
        functions.extend(env.methods.clone());
        Self {
            scopes: vec![env.globals.clone()],
            functions,
            classes: env.classes.clone(),
            current_return: Option::None,
            current_class: Option::None,
            in_async: false,
            expr_types: HashMap::new(),
            diagnostics: DiagnosticBag::new(),
        }
    }

    fn finish(self) -> TypedModule {
        let globals = self.scopes.into_iter().next().unwrap_or_default();
        TypedModule {
            diagnostics: self.diagnostics,
            expr_types: self.expr_types,
            globals,
            functions: self.functions,
            classes: self.classes,
        }
    }

    fn check_module(&mut self, module: &Module) {
        for stmt in &module.body {
            if let StmtKind::Function(function) = &stmt.kind {
                self.declare_function(function, Option::None);
            }
            if let StmtKind::Class(class) = &stmt.kind {
                self.classes.insert(class.name.clone());
                for item in &class.body {
                    if let StmtKind::Function(function) = &item.kind {
                        self.declare_function(function, Some(class.name.as_str()));
                    }
                }
            }
        }
        for stmt in &module.body {
            self.check_stmt(stmt);
        }
    }

    fn declare_function(&mut self, function: &FunctionDef, class_name: Option<&str>) {
        let mut params = Vec::new();
        for (index, param) in function.params.iter().enumerate() {
            let ty = if index == 0 && param.name == "self" {
                class_name.map_or(Type::Any, |name| Type::Class(name.to_string()))
            } else {
                self.resolve_annotation(param.annotation.as_ref())
                    .unwrap_or(Type::Any)
            };
            params.push(ty);
        }
        let return_type = self
            .resolve_annotation(function.return_type.as_ref())
            .unwrap_or(Type::Any);
        let key = class_name.map_or_else(
            || function.name.clone(),
            |class| format!("{class}.{}", function.name),
        );
        self.functions.insert(
            key,
            FunctionSig {
                params,
                return_type,
            },
        );
    }

    fn check_stmt(&mut self, stmt: &Stmt) {
        match &stmt.kind {
            StmtKind::Expr(expr) => {
                self.infer_expr(expr);
            }
            StmtKind::Assign {
                name,
                annotation,
                value,
            } => self.check_assign(name, annotation.as_ref(), value),
            StmtKind::Function(function) => self.check_function(function),
            StmtKind::Class(class) => self.check_class(class),
            StmtKind::AssignAttr { target, value, .. } => {
                self.infer_expr(target);
                self.infer_expr(value);
            }
            StmtKind::AssignIndex {
                target,
                index,
                value,
            } => {
                self.infer_expr(target);
                self.infer_expr(index);
                self.infer_expr(value);
            }
            StmtKind::Break
            | StmtKind::Continue
            | StmtKind::Pass
            | StmtKind::Import { .. }
            | StmtKind::ImportFrom { .. } => {}
            StmtKind::Const {
                name,
                annotation,
                value,
            } => {
                self.check_assign(name, annotation.as_ref(), value);
                if let Some(scope) = self.scopes.last_mut()
                    && let Some(binding) = scope.get_mut(name)
                {
                    binding.constant = true;
                }
            }
            StmtKind::Try {
                body,
                handlers,
                finally_body,
            } => {
                self.check_block(body);
                for handler in handlers {
                    if let Some(alias) = &handler.alias {
                        self.bind(alias, Type::Any, false);
                    }
                    self.check_block(&handler.body);
                }
                self.check_block(finally_body);
            }
            StmtKind::Raise(value) => {
                if let Some(value) = value {
                    self.infer_expr(value);
                }
            }
            StmtKind::Return(value) => self.check_return(value.as_ref(), stmt),
            StmtKind::If {
                condition,
                then_body,
                elifs,
                else_body,
            } => {
                self.infer_expr(condition);
                self.check_block(then_body);
                for (elif_cond, elif_body) in elifs {
                    self.infer_expr(elif_cond);
                    self.check_block(elif_body);
                }
                self.check_block(else_body);
            }
            StmtKind::While { condition, body } => {
                self.infer_expr(condition);
                self.check_block(body);
            }
            StmtKind::For { name, iter, body } => {
                self.infer_expr(iter);
                self.bind(name, Type::Any, false);
                self.check_block(body);
            }
        }
    }

    fn check_block(&mut self, body: &[Stmt]) {
        for stmt in body {
            self.check_stmt(stmt);
        }
    }

    fn check_class(&mut self, class: &rsl_ast::ClassDef) {
        self.scopes.push(HashMap::new());
        let previous = self.current_class.replace(class.name.clone());
        for stmt in &class.body {
            self.check_stmt(stmt);
        }
        self.current_class = previous;
        self.scopes.pop();
        self.bind(class.name.clone(), Type::Any, false);
    }

    fn check_function(&mut self, function: &FunctionDef) {
        self.scopes.push(HashMap::new());
        let previous_return = self.current_return.clone();
        let previous_async = self.in_async;
        self.in_async = function.is_async;
        self.current_return = self.resolve_annotation(function.return_type.as_ref());
        for (index, param) in function.params.iter().enumerate() {
            let annotated = param.annotation.is_some()
                || (index == 0 && param.name == "self" && self.current_class.is_some());
            let ty = if index == 0 && param.name == "self" {
                self.current_class
                    .as_ref()
                    .map_or(Type::Any, |name| Type::Class(name.clone()))
            } else {
                self.resolve_annotation(param.annotation.as_ref())
                    .unwrap_or(Type::Any)
            };
            self.bind(param.name.clone(), ty, annotated);
        }
        self.check_block(&function.body);
        self.current_return = previous_return;
        self.in_async = previous_async;
        self.scopes.pop();
        if self.current_class.is_none() {
            self.bind(function.name.clone(), Type::Any, false);
        }
    }

    fn check_assign(&mut self, name: &str, annotation: Option<&TypeExpr>, value: &Expr) {
        let value_ty = self.infer_expr(value);
        if let Some(existing) = self.lookup(name)
            && existing.constant
        {
            self.diagnostics.push(Diagnostic::error(
                ErrorCode::ConstReassign,
                format!("cannot reassign constant `{name}`"),
                value.span,
            ));
        }
        if let Some(annotation) = annotation {
            let Some(declared) = self.resolve_type_expr(annotation) else {
                return;
            };
            self.expect_flow(
                &declared,
                &value_ty,
                value.span,
                ErrorCode::AssignMismatch,
                format!(
                    "cannot assign `{}` to annotated name `{name}: {}`",
                    value_ty.name(),
                    declared.name()
                ),
            );
            if let Some(existing) = self.lookup(name)
                && existing.annotated
                && existing.ty != declared
            {
                self.diagnostics.push(Diagnostic::error(
                    ErrorCode::RebindMismatch,
                    format!(
                        "annotated name `{name}` already has type `{}`",
                        existing.ty.name()
                    ),
                    annotation.span,
                ));
            }
            self.bind(name, declared, true);
            return;
        }

        if let Some(existing) = self.lookup(name)
            && existing.annotated
        {
            self.expect_flow(
                &existing.ty,
                &value_ty,
                value.span,
                ErrorCode::AssignMismatch,
                format!(
                    "cannot assign `{}` to annotated name `{name}: {}`",
                    value_ty.name(),
                    existing.ty.name()
                ),
            );
        }
        if self.lookup(name).is_none_or(|binding| !binding.annotated) {
            self.bind(name, Type::Any, false);
        }
    }

    fn check_return(&mut self, value: Option<&Expr>, stmt: &Stmt) {
        let actual = value.map_or(Type::None, |expr| self.infer_expr(expr));
        if let Some(expected) = self.current_return.clone() {
            self.expect_flow(
                &expected,
                &actual,
                value.map_or(stmt.span, |expr| expr.span),
                ErrorCode::ReturnMismatch,
                format!(
                    "expected return type `{}`, found `{}`",
                    expected.name(),
                    actual.name()
                ),
            );
        }
    }

    fn infer_expr(&mut self, expr: &Expr) -> Type {
        let ty = match &expr.kind {
            ExprKind::Int(_) => Type::Int,
            ExprKind::Float(_) => Type::Float,
            ExprKind::String(_) => Type::Str,
            ExprKind::Bool(_) => Type::Bool,
            ExprKind::None => Type::None,
            ExprKind::Name(name) => self.lookup(name).map_or(Type::Any, |binding| binding.ty),
            ExprKind::List(items) => {
                for item in items {
                    self.infer_expr(item);
                }
                Type::List
            }
            ExprKind::Dict(pairs) => {
                for (key, value) in pairs {
                    self.infer_expr(key);
                    self.infer_expr(value);
                }
                Type::Dict
            }
            ExprKind::Unary { expr, .. } => self.infer_expr(expr),
            ExprKind::Binary { left, op, right } => {
                let left_ty = self.infer_expr(left);
                let right_ty = self.infer_expr(right);
                match op {
                    rsl_ast::BinaryOp::Eq
                    | rsl_ast::BinaryOp::NotEq
                    | rsl_ast::BinaryOp::Lt
                    | rsl_ast::BinaryOp::LtEq
                    | rsl_ast::BinaryOp::Gt
                    | rsl_ast::BinaryOp::GtEq
                    | rsl_ast::BinaryOp::In => Type::Bool,
                    rsl_ast::BinaryOp::Div => Type::Float,
                    _ if left_ty == Type::Float || right_ty == Type::Float => Type::Float,
                    _ if left_ty == Type::Int && right_ty == Type::Int => Type::Int,
                    _ if left_ty == Type::Str && right_ty == Type::Str => Type::Str,
                    _ => Type::Any,
                }
            }
            ExprKind::Logical { left, right, .. } => {
                self.infer_expr(left);
                self.infer_expr(right);
                Type::Any
            }
            ExprKind::Call { callee, args } => self.infer_call(callee, args),
            ExprKind::Index { target, index } => {
                self.infer_expr(target);
                self.infer_expr(index);
                Type::Any
            }
            ExprKind::Attr { target, .. } => {
                self.infer_expr(target);
                Type::Any
            }
            ExprKind::Await(inner) => {
                self.infer_expr(inner);
                if !self.in_async {
                    self.diagnostics.push(Diagnostic::error(
                        ErrorCode::TypeError,
                        "`await` is only allowed inside `async def`",
                        expr.span,
                    ));
                }
                Type::Any
            }
        };
        self.expr_types.insert(expr.span, ty.clone());
        ty
    }

    fn infer_call(&mut self, callee: &Expr, args: &[Expr]) -> Type {
        let mut arg_types = Vec::new();
        for arg in args {
            arg_types.push(self.infer_expr(arg));
        }
        if let ExprKind::Name(name) = &callee.kind {
            self.infer_expr(callee);
            if name == "len" {
                return Type::Int;
            }
            if name == "range" {
                return Type::Any;
            }
            if name == "print" {
                return Type::None;
            }
            if name == "type" || name == "str" {
                return Type::Str;
            }
            if name == "int" {
                return Type::Int;
            }
            if self.classes.contains(name) {
                self.check_args(name, args, &arg_types, Option::None);
                return Type::Class(name.clone());
            }
            if let Some(sig) = self.functions.get(name).cloned() {
                self.check_args(name, args, &arg_types, Some(&sig));
                return sig.return_type;
            }
        }
        if let ExprKind::Attr { target, name } = &callee.kind {
            let target_ty = self.infer_expr(target);
            self.infer_expr(callee);
            if let Type::Class(class_name) = target_ty {
                let key = format!("{class_name}.{name}");
                if let Some(sig) = self.functions.get(&key).cloned() {
                    self.check_method_args(&key, args, &arg_types, &sig);
                    return sig.return_type;
                }
            }
            return Type::Any;
        }
        self.infer_expr(callee);
        Type::Any
    }

    fn check_args(
        &mut self,
        name: &str,
        args: &[Expr],
        arg_types: &[Type],
        sig: Option<&FunctionSig>,
    ) {
        let Some(sig) = sig else {
            return;
        };
        for (index, arg) in args.iter().enumerate() {
            if let (Some(expected), Some(actual)) = (sig.params.get(index), arg_types.get(index)) {
                self.expect_flow(
                    expected,
                    actual,
                    arg.span,
                    ErrorCode::ArgMismatch,
                    format!(
                        "argument {} of `{name}` expects `{}`, found `{}`",
                        index + 1,
                        expected.name(),
                        actual.name()
                    ),
                );
            }
        }
    }

    fn check_method_args(
        &mut self,
        name: &str,
        args: &[Expr],
        arg_types: &[Type],
        sig: &FunctionSig,
    ) {
        for (index, arg) in args.iter().enumerate() {
            let param_index = index + 1;
            if let (Some(expected), Some(actual)) =
                (sig.params.get(param_index), arg_types.get(index))
            {
                self.expect_flow(
                    expected,
                    actual,
                    arg.span,
                    ErrorCode::ArgMismatch,
                    format!(
                        "argument {} of `{name}` expects `{}`, found `{}`",
                        index + 1,
                        expected.name(),
                        actual.name()
                    ),
                );
            }
        }
    }

    fn expect_flow(
        &mut self,
        expected: &Type,
        actual: &Type,
        span: Span,
        code: ErrorCode,
        message: String,
    ) {
        if matches!(flow(expected, actual), Flow::Error) {
            self.diagnostics
                .push(Diagnostic::error(code, message, span));
        }
    }

    fn resolve_annotation(&mut self, annotation: Option<&TypeExpr>) -> Option<Type> {
        annotation.and_then(|annotation| self.resolve_type_expr(annotation))
    }

    fn resolve_type_expr(&mut self, annotation: &TypeExpr) -> Option<Type> {
        if let Some(ty) = Type::from_name(&annotation.name) {
            Some(ty)
        } else if self.classes.contains(&annotation.name) {
            Some(Type::Class(annotation.name.clone()))
        } else {
            self.diagnostics.push(Diagnostic::error(
                ErrorCode::UnknownType,
                format!("unknown type `{}`", annotation.name),
                annotation.span,
            ));
            Option::None
        }
    }

    fn bind(&mut self, name: impl Into<String>, ty: Type, annotated: bool) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(
                name.into(),
                Binding {
                    ty,
                    annotated,
                    constant: false,
                },
            );
        }
    }

    fn lookup(&self, name: &str) -> Option<Binding> {
        self.scopes
            .iter()
            .rev()
            .find_map(|scope| scope.get(name).cloned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rsl_diagnostics::{SourceFile, render_diagnostics_plain};

    #[test]
    fn accepts_annotated_function() {
        let source = "def add(a: int, b: int) -> int:\n    return a + b\nprint(add(1, 2))\n";
        let output = check_source(source);
        assert!(!output.diagnostics.has_errors());
    }

    #[test]
    fn accepts_any_flow_as_cast() {
        let source = "x = \"hi\"\nn: int = 1\nn = x\n";
        let output = check_source(source);
        assert!(!output.diagnostics.has_errors());
    }

    #[test]
    fn rejects_return_mismatch() {
        let source = "def add(a: int, b: int) -> int:\n    return \"hi\"\n";
        let output = check_source(source);
        assert!(output.diagnostics.has_errors());
        let file = SourceFile::new("bad.rspy", source);
        insta::assert_snapshot!(render_diagnostics_plain(
            &file,
            output.diagnostics.diagnostics()
        ));
    }
}
