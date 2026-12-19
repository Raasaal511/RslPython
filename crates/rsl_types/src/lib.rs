//! Gradual type checker that emits a typed module for compilation.

use std::collections::{HashMap, HashSet};

use rsl_ast::{
    Arg, BinaryOp, ClassDef, Expr, ExprKind, FormatPart, FunctionDef, Module, Param, ParamKind,
    Stmt, StmtKind, TypeExpr, UnaryOp,
};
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
    /// Tuple of unknown elements.
    Tuple,
    /// Dict of unknown keys and values.
    Dict,
    /// Set of unknown elements.
    Set,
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
            "tuple" => Self::Tuple,
            "dict" => Self::Dict,
            "set" => Self::Set,
            _ => return Option::None,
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
            Self::Tuple => "tuple",
            Self::Dict => "dict",
            Self::Set => "set",
            Self::Class(name) => name,
        }
    }

    /// Returns true when this type still needs a runtime representation check.
    #[must_use]
    pub const fn is_any(&self) -> bool {
        matches!(self, Self::Any)
    }

    const fn is_number(&self) -> bool {
        matches!(self, Self::Int | Self::Float)
    }
}

/// How a value may flow into an expected type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flow {
    /// Types already match, or the destination is dynamic.
    Ok,
    /// The value needs one runtime check.
    Cast,
    /// Concrete types disagree.
    Error,
}

/// Return type of a builtin function, when it never varies.
#[must_use]
pub fn builtin_return(name: &str) -> Type {
    match name {
        "len" | "int" | "ord" | "hash" | "id" => Type::Int,
        "float" => Type::Float,
        "str" | "repr" | "chr" | "input" => Type::Str,
        "bool" | "isinstance" | "issubclass" | "hasattr" | "callable" | "any" | "all" => Type::Bool,
        "list" | "sorted" => Type::List,
        "tuple" => Type::Tuple,
        "dict" => Type::Dict,
        "set" => Type::Set,
        "print" => Type::None,
        _ => Type::Any,
    }
}

/// Builtin functions and types, except exceptions. The runtime must define each of them.
pub const BUILTINS: &[&str] = &[
    "abs",
    "all",
    "any",
    "bool",
    "callable",
    "chr",
    "classmethod",
    "dict",
    "divmod",
    "enumerate",
    "filter",
    "float",
    "getattr",
    "hasattr",
    "hash",
    "id",
    "input",
    "int",
    "isinstance",
    "issubclass",
    "iter",
    "len",
    "list",
    "map",
    "max",
    "min",
    "next",
    "object",
    "ord",
    "pow",
    "print",
    "property",
    "range",
    "repr",
    "reversed",
    "round",
    "set",
    "setattr",
    "sorted",
    "staticmethod",
    "str",
    "sum",
    "super",
    "tuple",
    "type",
    "zip",
];

/// Builtin exception classes with their parents.
pub const EXCEPTIONS: &[(&str, &str)] = &[
    ("BaseException", ""),
    ("Exception", "BaseException"),
    ("ArithmeticError", "Exception"),
    ("ZeroDivisionError", "ArithmeticError"),
    ("OverflowError", "ArithmeticError"),
    ("AssertionError", "Exception"),
    ("AttributeError", "Exception"),
    ("ImportError", "Exception"),
    ("LookupError", "Exception"),
    ("IndexError", "LookupError"),
    ("KeyError", "LookupError"),
    ("NameError", "Exception"),
    ("UnboundLocalError", "NameError"),
    ("OSError", "Exception"),
    ("HttpError", "OSError"),
    ("TimeoutError", "OSError"),
    ("RuntimeError", "Exception"),
    ("RecursionError", "RuntimeError"),
    ("NotImplementedError", "RuntimeError"),
    ("StopIteration", "Exception"),
    ("TypeError", "Exception"),
    ("ValueError", "Exception"),
];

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

/// Parameter known to the checker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParamSig {
    /// Parameter name.
    pub name: String,
    /// Parameter type.
    pub ty: Type,
    /// How the parameter receives arguments.
    pub kind: ParamKind,
}

/// Function signature known to the checker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FunctionSig {
    /// Parameters, aligned with the definition.
    pub params: Vec<ParamSig>,
    /// Return type. Unannotated functions return `Any`.
    pub return_type: Type,
}

/// Class known to the checker.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClassSig {
    /// Names of statically known bases.
    pub bases: Vec<String>,
    /// Whether a base could not be resolved statically.
    pub opaque: bool,
    /// Original name of a class imported under another one.
    pub original: Option<String>,
}

/// Persistent names visible to a later check or compile.
#[derive(Clone, Debug, Default)]
pub struct TypeEnv {
    /// Global bindings.
    pub globals: HashMap<String, Binding>,
    /// Function signatures, with methods keyed by `Class.method`.
    pub functions: HashMap<String, FunctionSig>,
    /// Known classes.
    pub classes: HashMap<String, ClassSig>,
}

impl TypeEnv {
    /// Resolves an annotation name.
    #[must_use]
    pub fn resolve(&self, name: &str) -> Option<Type> {
        if let Some(ty) = Type::from_name(name) {
            return Some(ty);
        }
        if let Some(class) = self.classes.get(name) {
            let original = class.original.as_deref().unwrap_or(name);
            return Some(Type::Class(original.to_string()));
        }
        EXCEPTIONS
            .iter()
            .any(|(exception, _)| *exception == name)
            .then(|| Type::Class(name.to_string()))
    }

    /// Classifies a value flow into an expected type.
    #[must_use]
    pub fn flow(&self, expected: &Type, actual: &Type) -> Flow {
        if expected == actual || expected.is_any() {
            return Flow::Ok;
        }
        match (expected, actual) {
            (_, Type::Any) => Flow::Cast,
            (Type::Class(expected), Type::Class(actual)) => {
                match (
                    self.inherits(actual, expected),
                    self.inherits(expected, actual),
                ) {
                    (Some(true), _) => Flow::Ok,
                    (None, _) | (_, None | Some(true)) => Flow::Cast,
                    _ => Flow::Error,
                }
            }
            _ => Flow::Error,
        }
    }

    /// Returns whether `class` inherits `base`, or `None` when that is not known statically.
    fn inherits(&self, class: &str, base: &str) -> Option<bool> {
        let mut pending = vec![class];
        let mut seen = HashSet::new();
        let mut opaque = false;
        while let Some(name) = pending.pop() {
            if name == base {
                return Some(true);
            }
            if !seen.insert(name) {
                continue;
            }
            if let Some(sig) = self.classes.get(name) {
                opaque |= sig.opaque;
                pending.extend(sig.bases.iter().map(String::as_str));
            } else if let Some((_, parent)) = EXCEPTIONS.iter().find(|(known, _)| *known == name) {
                pending.push(parent);
            }
        }
        (!opaque).then_some(false)
    }
}

/// Type-check output.
#[derive(Clone, Debug)]
pub struct CheckOutput {
    /// Diagnostics produced by the checker.
    pub diagnostics: DiagnosticBag,
}

/// Typed module consumed by the compiler.
#[derive(Clone, Debug, Default)]
pub struct TypedModule {
    /// Diagnostics produced by the checker.
    pub diagnostics: DiagnosticBag,
    /// Global names, signatures, and classes after this module.
    pub env: TypeEnv,
    expr_types: HashMap<Span, Type>,
    unproven: HashSet<Span>,
}

impl TypedModule {
    /// Returns the inferred type of an expression.
    #[must_use]
    pub fn expr_type(&self, span: Span) -> Type {
        self.expr_types.get(&span).cloned().unwrap_or(Type::Any)
    }

    /// Returns true when a value needs a runtime check before it is stored as `expected`.
    #[must_use]
    pub fn needs_cast(&self, expected: &Type, value: Span) -> bool {
        !expected.is_any()
            && (self.unproven.contains(&value)
                || self.env.flow(expected, &self.expr_type(value)) != Flow::Ok)
    }
}

/// Collects annotated names assigned directly in a body, without nested functions or classes.
#[must_use]
pub fn declared_types(body: &[Stmt]) -> HashMap<String, TypeExpr> {
    let mut names = HashMap::new();
    walk_statements(body, &mut |stmt| {
        if let StmtKind::Assign {
            name,
            annotation: Some(annotation),
            ..
        }
        | StmtKind::Const {
            name,
            annotation: Some(annotation),
            ..
        } = &stmt.kind
        {
            names
                .entry(name.clone())
                .or_insert_with(|| annotation.clone());
        }
    });
    names
}

/// Visits statements of one scope, entering blocks but not nested functions or classes.
pub fn walk_statements<'a>(body: &'a [Stmt], visit: &mut impl FnMut(&'a Stmt)) {
    for stmt in body {
        visit(stmt);
        match &stmt.kind {
            StmtKind::If {
                then_body,
                elifs,
                else_body,
                ..
            } => {
                walk_statements(then_body, visit);
                for (_, body) in elifs {
                    walk_statements(body, visit);
                }
                walk_statements(else_body, visit);
            }
            StmtKind::While { body, .. }
            | StmtKind::For { body, .. }
            | StmtKind::With { body, .. } => walk_statements(body, visit),
            StmtKind::Try {
                body,
                handlers,
                else_body,
                finally_body,
            } => {
                walk_statements(body, visit);
                for handler in handlers {
                    walk_statements(&handler.body, visit);
                }
                walk_statements(else_body, visit);
                walk_statements(finally_body, visit);
            }
            _ => {}
        }
    }
}

/// Calls `visit` for every name bound by a statement itself, not by its nested blocks.
pub fn bound_names<'a>(stmt: &'a Stmt, visit: &mut impl FnMut(&'a str)) {
    match &stmt.kind {
        StmtKind::Assign { name, .. } | StmtKind::Const { name, .. } => visit(name),
        StmtKind::Function(function) => visit(&function.name),
        StmtKind::Class(class) => visit(&class.name),
        StmtKind::Unpack { targets, .. } => {
            for target in targets {
                target_names(target, visit);
            }
        }
        StmtKind::AugAssign { target, .. } | StmtKind::For { target, .. } => {
            target_names(target, visit);
        }
        StmtKind::With { items, .. } => {
            for target in items.iter().filter_map(|(_, target)| target.as_ref()) {
                target_names(target, visit);
            }
        }
        StmtKind::Try { handlers, .. } => {
            for alias in handlers.iter().filter_map(|handler| handler.alias.as_ref()) {
                visit(alias);
            }
        }
        StmtKind::Import { module, alias } => visit(import_binding(module, alias.as_deref())),
        StmtKind::ImportFrom { names, .. } => {
            for (name, alias) in names {
                visit(alias.as_deref().unwrap_or(name));
            }
        }
        _ => {}
    }
}

/// Name bound by `import module as alias`.
#[must_use]
pub fn import_binding<'a>(module: &'a str, alias: Option<&'a str>) -> &'a str {
    alias.unwrap_or_else(|| module.rsplit('.').next().unwrap_or(module))
}

/// Calls `visit` for every name inside an assignment target.
pub fn target_names<'a>(target: &'a Expr, visit: &mut impl FnMut(&'a str)) {
    match &target.kind {
        ExprKind::Name(name) => visit(name),
        ExprKind::Tuple(items) | ExprKind::List(items) => {
            for item in items {
                target_names(item, visit);
            }
        }
        _ => {}
    }
}

/// Parses and type-checks source.
#[must_use]
pub fn check_source(source: &str) -> CheckOutput {
    let parsed = parse(source);
    let mut diagnostics = parsed.diagnostics;
    if !diagnostics.has_errors() {
        let typed = check_module_in(&parsed.module, &TypeEnv::default());
        for diagnostic in typed.diagnostics.into_diagnostics() {
            diagnostics.push(diagnostic);
        }
    }
    CheckOutput { diagnostics }
}

/// Type-checks a parsed module against a persistent environment.
#[must_use]
pub fn check_module_in(module: &Module, env: &TypeEnv) -> TypedModule {
    let mut checker = Checker::new(env);
    checker.check_module(module);
    let mut out = checker.out;
    if let Some(globals) = checker.scopes.into_iter().next() {
        out.env.globals = globals.names;
    }
    out
}

#[derive(Default)]
struct Scope {
    names: HashMap<String, Binding>,
    /// Names declared `global` or `nonlocal`.
    outer: HashSet<String>,
    is_class: bool,
}

struct Checker {
    scopes: Vec<Scope>,
    return_types: Vec<Option<Type>>,
    current_class: Option<String>,
    in_async: bool,
    /// Module-level `const` names.
    constants: HashSet<String>,
    /// Signatures from this module whose name is bound exactly once.
    stable: HashSet<String>,
    out: TypedModule,
}

impl Checker {
    fn new(env: &TypeEnv) -> Self {
        Self {
            scopes: vec![Scope {
                names: env.globals.clone(),
                ..Scope::default()
            }],
            return_types: Vec::new(),
            current_class: Option::None,
            in_async: false,
            constants: env
                .globals
                .iter()
                .filter(|(_, binding)| binding.constant)
                .map(|(name, _)| name.clone())
                .collect(),
            stable: HashSet::new(),
            out: TypedModule {
                env: env.clone(),
                ..TypedModule::default()
            },
        }
    }

    fn error(&mut self, code: ErrorCode, message: impl Into<String>, span: Span) {
        self.out
            .diagnostics
            .push(Diagnostic::error(code, message, span));
    }

    fn check_module(&mut self, module: &Module) {
        let mut counts: HashMap<&str, usize> = HashMap::new();
        walk_statements(&module.body, &mut |stmt| {
            bound_names(stmt, &mut |name| *counts.entry(name).or_default() += 1);
        });
        // A name written by a function through `global` can change at any time.
        let mut rebound = HashSet::new();
        collect_globals(&module.body, &mut rebound);
        let mut classes = Vec::new();
        walk_statements(&module.body, &mut |stmt| match &stmt.kind {
            StmtKind::Class(class) => classes.push(class),
            StmtKind::Const { name, .. } => {
                self.constants.insert(name.clone());
            }
            StmtKind::ImportFrom { names, .. } => {
                for (name, alias) in names {
                    // An imported name may be used as an annotation; its bases are unknown here.
                    let sig = ClassSig {
                        opaque: true,
                        original: Some(name.clone()),
                        ..ClassSig::default()
                    };
                    let bound = alias.as_ref().unwrap_or(name).clone();
                    self.out.env.classes.insert(bound, sig.clone());
                    self.out.env.classes.entry(name.clone()).or_insert(sig);
                }
            }
            _ => {}
        });
        for name in counts.keys() {
            self.out.env.functions.remove(*name);
        }
        for class in &classes {
            let sig = class_sig(class);
            self.out.env.classes.insert(class.name.clone(), sig);
        }
        for class in &classes {
            for item in &class.body {
                if let StmtKind::Function(function) = &item.kind
                    && function.decorators.is_empty()
                {
                    let sig = self.signature(function, Some(&class.name));
                    self.out
                        .env
                        .functions
                        .insert(format!("{}.{}", class.name, function.name), sig);
                }
            }
        }
        for stmt in &module.body {
            let (name, plain) = match &stmt.kind {
                StmtKind::Function(function) => (&function.name, function.decorators.is_empty()),
                StmtKind::Class(class) => (&class.name, class.decorators.is_empty()),
                _ => continue,
            };
            if !plain || counts.get(name.as_str()) != Some(&1) || rebound.contains(name.as_str()) {
                continue;
            }
            self.stable.insert(name.clone());
            if let StmtKind::Function(function) = &stmt.kind {
                let sig = self.signature(function, Option::None);
                self.out.env.functions.insert(name.clone(), sig);
            }
        }
        self.predeclare(&module.body);
        self.check_block(&module.body);
    }

    /// Declares annotated names before the body, so earlier writes keep the contract too.
    fn predeclare(&mut self, body: &[Stmt]) {
        for (name, annotation) in declared_types(body) {
            if let Some(ty) = self.out.env.resolve(&annotation.name)
                && self.local(&name).is_none_or(|binding| !binding.annotated)
            {
                self.bind(&name, ty, true);
            }
        }
    }

    fn signature(&self, function: &FunctionDef, class: Option<&str>) -> FunctionSig {
        let params = function
            .params
            .iter()
            .enumerate()
            .map(|(index, param)| ParamSig {
                name: param.name.clone(),
                ty: self.param_type(param, if index == 0 { class } else { Option::None }),
                kind: param.kind,
            })
            .collect();
        let return_type = function
            .return_type
            .as_ref()
            .and_then(|ty| self.out.env.resolve(&ty.name))
            .unwrap_or(Type::Any);
        FunctionSig {
            params,
            return_type,
        }
    }

    fn param_type(&self, param: &Param, class: Option<&str>) -> Type {
        if let Some(class) = class
            && param.name == "self"
        {
            return Type::Class(class.to_string());
        }
        param
            .annotation
            .as_ref()
            .and_then(|ty| self.out.env.resolve(&ty.name))
            .unwrap_or(Type::Any)
    }

    fn check_block(&mut self, body: &[Stmt]) {
        for stmt in body {
            self.check_stmt(stmt);
        }
    }

    fn check_stmt(&mut self, stmt: &Stmt) {
        if matches!(
            stmt.kind,
            StmtKind::Function(_)
                | StmtKind::Class(_)
                | StmtKind::Import { .. }
                | StmtKind::ImportFrom { .. }
                | StmtKind::Try { .. }
        ) {
            bound_names(stmt, &mut |name| self.reject_const(name, stmt.span));
        }
        match &stmt.kind {
            StmtKind::Expr(expr) => {
                self.infer(expr);
            }
            StmtKind::Assign {
                name,
                annotation,
                value,
            } => self.check_assign(name, annotation.as_ref(), value),
            StmtKind::Const {
                name,
                annotation,
                value,
            } => {
                self.check_assign(name, annotation.as_ref(), value);
                if let Some(binding) = self.target_scope(name).names.get_mut(name) {
                    binding.constant = true;
                }
            }
            StmtKind::Unpack { targets, value } => {
                let ty = self.infer(value);
                for target in targets {
                    if let ExprKind::Name(name) = &target.kind {
                        self.check_store(name, &ty, value.span);
                    } else {
                        self.check_target(target);
                    }
                }
            }
            StmtKind::AugAssign { target, op, value } => {
                let left = self.infer(target);
                let right = self.infer(value);
                if let ExprKind::Name(name) = &target.kind {
                    self.check_store(name, &binary_type(&left, *op, &right), stmt.span);
                }
            }
            StmtKind::Function(function) => self.check_function(function),
            StmtKind::Class(class) => self.check_class(class),
            StmtKind::AssignAttr { target, value, .. } => {
                self.infer(target);
                self.infer(value);
            }
            StmtKind::AssignIndex {
                target,
                index,
                value,
            } => {
                self.infer(target);
                self.infer(index);
                self.infer(value);
            }
            StmtKind::Delete(targets) => {
                for target in targets {
                    self.infer(target);
                }
            }
            StmtKind::Assert { condition, message } => {
                self.infer(condition);
                if let Some(message) = message {
                    self.infer(message);
                }
            }
            StmtKind::Global(names) | StmtKind::Nonlocal(names) => {
                if matches!(stmt.kind, StmtKind::Global(_))
                    && let Some(name) = names.iter().find(|name| self.constants.contains(*name))
                {
                    self.error(
                        ErrorCode::ConstReassign,
                        format!("constant `{name}` cannot be declared `global` for writing"),
                        stmt.span,
                    );
                }
                if let Some(scope) = self.scopes.last_mut() {
                    scope.outer.extend(names.iter().cloned());
                }
            }
            StmtKind::Break | StmtKind::Continue | StmtKind::Pass => {}
            StmtKind::Import { .. } | StmtKind::ImportFrom { .. } => {
                bound_names(stmt, &mut |name| self.bind_dynamic(name));
            }
            StmtKind::Try {
                body,
                handlers,
                else_body,
                finally_body,
            } => {
                self.check_block(body);
                for handler in handlers {
                    if let Some(kind) = &handler.kind {
                        self.infer(kind);
                    }
                    if let Some(alias) = &handler.alias {
                        self.bind_dynamic(alias);
                    }
                    self.check_block(&handler.body);
                }
                self.check_block(else_body);
                self.check_block(finally_body);
            }
            StmtKind::With { items, body } => {
                for (manager, target) in items {
                    self.infer(manager);
                    if let Some(target) = target {
                        self.check_target(target);
                    }
                }
                self.check_block(body);
            }
            StmtKind::Raise(value) => {
                if let Some(value) = value {
                    self.infer(value);
                }
            }
            StmtKind::Return(value) => self.check_return(value.as_ref(), stmt.span),
            StmtKind::If {
                condition,
                then_body,
                elifs,
                else_body,
            } => {
                self.infer(condition);
                self.check_block(then_body);
                for (condition, body) in elifs {
                    self.infer(condition);
                    self.check_block(body);
                }
                self.check_block(else_body);
            }
            StmtKind::While { condition, body } => {
                self.infer(condition);
                self.check_block(body);
            }
            StmtKind::For { target, iter, body } => {
                self.infer(iter);
                self.check_target(target);
                self.check_block(body);
            }
        }
    }

    /// Binds names of a dynamic store and checks the other parts of the target.
    fn check_target(&mut self, target: &Expr) {
        match &target.kind {
            ExprKind::Name(name) => {
                self.reject_const(name, target.span);
                self.bind_dynamic(name);
            }
            ExprKind::Tuple(items) | ExprKind::List(items) => {
                for item in items {
                    self.check_target(item);
                }
            }
            _ => {
                self.infer(target);
            }
        }
    }

    fn check_class(&mut self, class: &ClassDef) {
        for expr in class.bases.iter().chain(&class.decorators) {
            self.infer(expr);
        }
        self.scopes.push(Scope {
            is_class: true,
            ..Scope::default()
        });
        let previous = self.current_class.replace(class.name.clone());
        self.predeclare(&class.body);
        self.check_block(&class.body);
        self.current_class = previous;
        self.scopes.pop();
        self.bind_dynamic(&class.name);
    }

    fn check_function(&mut self, function: &FunctionDef) {
        for decorator in &function.decorators {
            self.infer(decorator);
        }
        let class = self.current_class.take();
        for param in &function.params {
            if let Some(default) = &param.default {
                let actual = self.infer(default);
                let expected = self.param_type(param, Option::None);
                // `None` is the usual "not given" marker, but it would break the contract.
                self.expect_flow(
                    &expected,
                    &actual,
                    default.span,
                    ErrorCode::ArgMismatch,
                    &format!("default of `{}`", param.name),
                );
            }
            if let Some(annotation) = &param.annotation {
                self.resolve(annotation);
            }
        }
        let return_type = function
            .return_type
            .as_ref()
            .and_then(|annotation| self.resolve(annotation));
        self.scopes.push(Scope::default());
        for (index, param) in function.params.iter().enumerate() {
            let owner = if index == 0 {
                class.as_deref()
            } else {
                Option::None
            };
            let ty = match param.kind {
                ParamKind::Star => Type::Tuple,
                ParamKind::DoubleStar => Type::Dict,
                _ => self.param_type(param, owner),
            };
            let annotated = !ty.is_any();
            self.bind(&param.name, ty, annotated);
        }
        self.predeclare(&function.body);
        let was_async = std::mem::replace(&mut self.in_async, function.is_async);
        self.return_types.push(return_type);
        self.check_block(&function.body);
        self.return_types.pop();
        self.in_async = was_async;
        self.scopes.pop();
        self.current_class = class;
        self.bind_dynamic(&function.name);
    }

    fn check_assign(&mut self, name: &str, annotation: Option<&TypeExpr>, value: &Expr) {
        let actual = self.infer(value);
        if let Some(annotation) = annotation {
            let Some(declared) = self.resolve(annotation) else {
                return;
            };
            if let Some(existing) = self.local(name)
                && existing.annotated
                && existing.ty != declared
            {
                let message = format!(
                    "annotated name `{name}` already has type `{}`",
                    existing.ty.name()
                );
                self.error(ErrorCode::RebindMismatch, message, annotation.span);
                return;
            }
            self.reject_const(name, value.span);
            self.bind(name, declared, true);
        }
        self.check_store(name, &actual, value.span);
    }

    fn reject_const(&mut self, name: &str, span: Span) {
        if self.local(name).is_some_and(|binding| binding.constant) {
            self.error(
                ErrorCode::ConstReassign,
                format!("cannot reassign constant `{name}`"),
                span,
            );
        }
    }

    fn check_store(&mut self, name: &str, actual: &Type, span: Span) {
        self.reject_const(name, span);
        if let Some(existing) = self.local(name)
            && existing.annotated
        {
            if self.out.env.flow(&existing.ty, actual) == Flow::Error {
                self.error(
                    ErrorCode::AssignMismatch,
                    format!(
                        "cannot assign `{}` to annotated name `{name}: {}`",
                        actual.name(),
                        existing.ty.name()
                    ),
                    span,
                );
            }
            return;
        }
        self.bind_dynamic(name);
    }

    fn check_return(&mut self, value: Option<&Expr>, span: Span) {
        let actual = value.map_or(Type::None, |expr| self.infer(expr));
        if let Some(Some(expected)) = self.return_types.last().cloned()
            && self.out.env.flow(&expected, &actual) == Flow::Error
        {
            self.error(
                ErrorCode::ReturnMismatch,
                format!(
                    "expected return type `{}`, found `{}`",
                    expected.name(),
                    actual.name()
                ),
                value.map_or(span, |expr| expr.span),
            );
        }
    }

    fn infer(&mut self, expr: &Expr) -> Type {
        let ty = self.infer_kind(expr);
        self.out.expr_types.insert(expr.span, ty.clone());
        ty
    }

    fn infer_all<'a>(&mut self, items: impl IntoIterator<Item = &'a Expr>) {
        for item in items {
            self.infer(item);
        }
    }

    /// Marks `span` as needing a check when any operand does.
    fn propagate(&mut self, span: Span, operands: &[&Expr]) {
        if operands
            .iter()
            .any(|operand| self.out.unproven.contains(&operand.span))
        {
            self.out.unproven.insert(span);
        }
    }

    fn infer_kind(&mut self, expr: &Expr) -> Type {
        match &expr.kind {
            ExprKind::Int(_) | ExprKind::BigInt(_) => Type::Int,
            ExprKind::Float(_) => Type::Float,
            ExprKind::String(_) => Type::Str,
            ExprKind::Bool(_) => Type::Bool,
            ExprKind::None => Type::None,
            ExprKind::Name(name) => self.lookup(name).map_or(Type::Any, |binding| binding.ty),
            ExprKind::List(items) => {
                self.infer_all(items);
                Type::List
            }
            ExprKind::Tuple(items) => {
                self.infer_all(items);
                Type::Tuple
            }
            ExprKind::Set(items) => {
                self.infer_all(items);
                Type::Set
            }
            ExprKind::Dict(pairs) => {
                for (key, value) in pairs {
                    self.infer(key);
                    self.infer(value);
                }
                Type::Dict
            }
            ExprKind::Format(parts) => {
                for part in parts {
                    if let FormatPart::Value { expr, .. } = part {
                        self.infer(expr);
                    }
                }
                Type::Str
            }
            ExprKind::Slice { lower, upper, step } => {
                self.infer_all(
                    [lower, upper, step]
                        .into_iter()
                        .flatten()
                        .map(AsRef::as_ref),
                );
                Type::Any
            }
            ExprKind::Unary { op, expr: operand } => {
                let ty = self.infer(operand);
                self.propagate(expr.span, &[operand]);
                match (op, ty) {
                    (UnaryOp::Not, _) => Type::Bool,
                    (_, Type::Int | Type::Bool) => Type::Int,
                    (UnaryOp::Plus | UnaryOp::Minus, Type::Float) => Type::Float,
                    _ => Type::Any,
                }
            }
            ExprKind::Binary { left, op, right } => {
                let left_type = self.infer(left);
                let right_type = self.infer(right);
                if !op.is_comparison() {
                    self.propagate(expr.span, &[left, right]);
                }
                binary_type(&left_type, *op, &right_type)
            }
            ExprKind::Chain { first, rest } => {
                self.infer(first);
                self.infer_all(rest.iter().map(|(_, expr)| expr));
                Type::Bool
            }
            ExprKind::Logical { left, right, .. } => {
                let left_type = self.infer(left);
                let right_type = self.infer(right);
                self.propagate(expr.span, &[left, right]);
                join(left_type, &right_type)
            }
            ExprKind::IfElse {
                condition,
                then,
                otherwise,
            } => {
                self.infer(condition);
                let then_type = self.infer(then);
                let otherwise_type = self.infer(otherwise);
                self.propagate(expr.span, &[then, otherwise]);
                join(then_type, &otherwise_type)
            }
            ExprKind::Lambda { params, body } => {
                for default in params.iter().filter_map(|param| param.default.as_ref()) {
                    self.infer(default);
                }
                self.scopes.push(Scope::default());
                for param in params {
                    self.bind(&param.name, Type::Any, false);
                }
                let was_async = std::mem::replace(&mut self.in_async, false);
                self.infer(body);
                self.in_async = was_async;
                self.scopes.pop();
                Type::Any
            }
            ExprKind::Comprehension {
                kind,
                element,
                value,
                clauses,
            } => {
                self.scopes.push(Scope::default());
                for clause in clauses {
                    self.infer(&clause.iter);
                    target_names(&clause.target, &mut |name| {
                        self.bind(name, Type::Any, false);
                    });
                    self.infer_all(&clause.filters);
                }
                self.infer(element);
                if let Some(value) = value {
                    self.infer(value);
                }
                self.scopes.pop();
                match kind {
                    rsl_ast::ComprehensionKind::List => Type::List,
                    rsl_ast::ComprehensionKind::Set => Type::Set,
                    rsl_ast::ComprehensionKind::Dict => Type::Dict,
                }
            }
            ExprKind::Call { callee, args } => self.infer_call(callee, args, expr.span),
            ExprKind::Index { target, index } => {
                let target_type = self.infer(target);
                self.infer(index);
                let slice = matches!(index.kind, ExprKind::Slice { .. });
                match target_type {
                    Type::Str => Type::Str,
                    Type::List | Type::Tuple if slice => target_type,
                    _ => Type::Any,
                }
            }
            ExprKind::Attr { target, .. } => {
                self.infer(target);
                Type::Any
            }
            ExprKind::Await(inner) => {
                self.infer(inner);
                if !self.in_async {
                    self.error(
                        ErrorCode::TypeError,
                        "`await` is only allowed inside `async def`",
                        expr.span,
                    );
                }
                Type::Any
            }
        }
    }

    fn infer_call(&mut self, callee: &Expr, args: &[Arg], span: Span) -> Type {
        for arg in args {
            self.infer(arg.expr());
        }
        match &callee.kind {
            ExprKind::Name(name) => {
                self.infer(callee);
                let shadowed = self.scopes[1..]
                    .iter()
                    .any(|scope| scope.names.contains_key(name));
                if shadowed {
                    return Type::Any;
                }
                if self.stable.contains(name) && self.out.env.classes.contains_key(name) {
                    if let Some(sig) = self
                        .out
                        .env
                        .functions
                        .get(&format!("{name}.__init__"))
                        .cloned()
                    {
                        self.check_args(name, args, &sig, 1);
                    }
                    return Type::Class(name.clone());
                }
                if let Some(sig) = self.out.env.functions.get(name).cloned() {
                    self.check_args(name, args, &sig, 0);
                    if !self.stable.contains(name) {
                        self.out.unproven.insert(span);
                    }
                    return sig.return_type;
                }
                if self.lookup(name).is_none() {
                    return builtin_return(name);
                }
                Type::Any
            }
            ExprKind::Attr { target, name } => {
                let target_type = self.infer(target);
                self.infer(callee);
                if let Type::Class(class) = target_type {
                    let key = format!("{class}.{name}");
                    if let Some(sig) = self.out.env.functions.get(&key).cloned() {
                        self.check_args(&key, args, &sig, 1);
                        // A subclass may override the method, so the result is not proven.
                        self.out.unproven.insert(span);
                        return sig.return_type;
                    }
                }
                Type::Any
            }
            _ => {
                self.infer(callee);
                Type::Any
            }
        }
    }

    fn check_args(&mut self, name: &str, args: &[Arg], sig: &FunctionSig, skip: usize) {
        let mut position = skip;
        for (index, arg) in args.iter().enumerate() {
            let param = match arg {
                Arg::Positional(_) => {
                    position += 1;
                    sig.params
                        .get(position - 1)
                        .filter(|param| param.kind == ParamKind::Normal)
                }
                Arg::Keyword(key, _) => sig.params.iter().find(|param| param.name == *key),
                Arg::Star(_) | Arg::DoubleStar(_) => return,
            };
            if let Some(param) = param {
                let actual = self.out.expr_type(arg.expr().span);
                self.expect_flow(
                    &param.ty,
                    &actual,
                    arg.expr().span,
                    ErrorCode::ArgMismatch,
                    &format!("argument {} of `{name}`", index + 1),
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
        what: &str,
    ) {
        if self.out.env.flow(expected, actual) == Flow::Error {
            self.error(
                code,
                format!(
                    "{what} expects `{}`, found `{}`",
                    expected.name(),
                    actual.name()
                ),
                span,
            );
        }
    }

    fn resolve(&mut self, annotation: &TypeExpr) -> Option<Type> {
        let resolved = self.out.env.resolve(&annotation.name);
        if resolved.is_none() {
            self.error(
                ErrorCode::UnknownType,
                format!("unknown type `{}`", annotation.name),
                annotation.span,
            );
        }
        resolved
    }

    /// Index of the scope that an assignment to `name` writes.
    fn target_index(&self, name: &str) -> usize {
        let last = self.scopes.len() - 1;
        if !self.scopes[last].outer.contains(name) {
            return last;
        }
        (0..last)
            .rev()
            .find(|index| {
                !self.scopes[*index].is_class && self.scopes[*index].names.contains_key(name)
            })
            .unwrap_or(0)
    }

    fn target_scope(&mut self, name: &str) -> &mut Scope {
        let index = self.target_index(name);
        &mut self.scopes[index]
    }

    /// Binding that an assignment to `name` would replace.
    fn local(&self, name: &str) -> Option<Binding> {
        self.scopes[self.target_index(name)]
            .names
            .get(name)
            .cloned()
    }

    fn bind(&mut self, name: &str, ty: Type, annotated: bool) {
        self.target_scope(name).names.insert(
            name.to_string(),
            Binding {
                ty,
                annotated,
                constant: false,
            },
        );
    }

    /// Records a store of an unknown value, which never loosens an annotated name.
    fn bind_dynamic(&mut self, name: &str) {
        if self.local(name).is_none_or(|binding| !binding.annotated) {
            self.bind(name, Type::Any, false);
        }
    }

    fn lookup(&self, name: &str) -> Option<Binding> {
        let last = self.scopes.len() - 1;
        self.scopes
            .iter()
            .enumerate()
            .rev()
            .filter(|(index, scope)| *index == last || !scope.is_class)
            .find_map(|(_, scope)| scope.names.get(name).cloned())
    }
}

fn class_sig(class: &ClassDef) -> ClassSig {
    let mut sig = ClassSig::default();
    for base in &class.bases {
        if let ExprKind::Name(name) = &base.kind {
            sig.bases.push(name.clone());
        } else {
            sig.opaque = true;
        }
    }
    sig
}

/// Collects names that nested functions declare `global`.
fn collect_globals<'a>(body: &'a [Stmt], names: &mut HashSet<&'a str>) {
    walk_statements(body, &mut |stmt| match &stmt.kind {
        StmtKind::Global(globals) => names.extend(globals.iter().map(String::as_str)),
        StmtKind::Function(function) => collect_globals(&function.body, names),
        StmtKind::Class(class) => collect_globals(&class.body, names),
        _ => {}
    });
}

fn join(left: Type, right: &Type) -> Type {
    if left == *right { left } else { Type::Any }
}

fn binary_type(left: &Type, op: BinaryOp, right: &Type) -> Type {
    if op.is_comparison() {
        return Type::Bool;
    }
    let numbers = left.is_number() && right.is_number();
    match op {
        BinaryOp::Div if numbers => Type::Float,
        BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul | BinaryOp::FloorDiv | BinaryOp::Mod
            if numbers =>
        {
            if *left == Type::Int && *right == Type::Int {
                Type::Int
            } else {
                Type::Float
            }
        }
        BinaryOp::Add if left == right && matches!(left, Type::Str | Type::List | Type::Tuple) => {
            left.clone()
        }
        BinaryOp::Mod if *left == Type::Str => Type::Str,
        BinaryOp::BitAnd | BinaryOp::BitOr | BinaryOp::BitXor | BinaryOp::Shl | BinaryOp::Shr
            if *left == Type::Int && *right == Type::Int =>
        {
            Type::Int
        }
        _ => Type::Any,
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
