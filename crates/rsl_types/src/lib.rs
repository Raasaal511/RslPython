//! Gradual type checker that emits a typed module for compilation.

mod members;
mod narrow;
mod native;
mod project;
mod ty;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;

use rsl_ast::{
    Arg, BinaryOp, ClassDef, Expr, ExprKind, FormatPart, FunctionDef, LogicalOp, Module, Param,
    ParamKind, Stmt, StmtKind, TypeExpr, TypeExprKind, UnaryOp,
};
use rsl_diagnostics::{Diagnostic, DiagnosticBag, ErrorCode, Span};
use rsl_parser::parse;

use crate::narrow::{Facts, shared_names};
pub use crate::native::{
    Moment, Names as NativeNames, fields as native_fields, methods as native_methods,
    statics as native_statics,
};
pub use crate::project::{Found, Project, absolute_module, find_module};
pub use crate::ty::{MethodSig, Type, builtin_method, builtin_methods};

/// How a value may flow into an expected type.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Flow {
    /// Types already match, or the destination is dynamic.
    Ok,
    /// The value needs one runtime check.
    Cast,
    /// Concrete types disagree.
    Error,
}

fn worst(flows: impl Iterator<Item = Flow>) -> Flow {
    flows.max().unwrap_or(Flow::Ok)
}

/// Return type of a builtin function, when it never varies.
#[must_use]
pub fn builtin_return(name: &str) -> Type {
    match name {
        "len" | "int" | "ord" | "hash" | "id" => Type::Int,
        "float" => Type::Float,
        "ascii" | "bin" | "chr" | "format" | "hex" | "input" | "oct" | "repr" | "str" => Type::Str,
        "bool" | "isinstance" | "issubclass" | "hasattr" | "callable" | "any" | "all" => Type::Bool,
        "list" | "sorted" => Type::List,
        "tuple" => Type::Tuple,
        "dict" => Type::Dict,
        "set" => Type::Set,
        "bytes" => Type::Bytes,
        "print" => Type::None,
        _ => Type::Any,
    }
}

/// Builtin functions and types, except exceptions. The runtime must define each of them.
pub const BUILTINS: &[&str] = &[
    "abs",
    "all",
    "any",
    "ascii",
    "bin",
    "bool",
    "bytes",
    "callable",
    "chr",
    "classmethod",
    "dict",
    "divmod",
    "enumerate",
    "exit",
    "filter",
    "float",
    "format",
    "getattr",
    "hasattr",
    "hash",
    "hex",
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
    "oct",
    "open",
    "ord",
    "pow",
    "print",
    "property",
    "quit",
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
    ("FrozenInstanceError", "AttributeError"),
    ("ImportError", "Exception"),
    ("LookupError", "Exception"),
    ("IndexError", "LookupError"),
    ("KeyError", "LookupError"),
    ("NameError", "Exception"),
    ("UnboundLocalError", "NameError"),
    ("OSError", "Exception"),
    ("FileExistsError", "OSError"),
    ("FileNotFoundError", "OSError"),
    ("IsADirectoryError", "OSError"),
    ("NotADirectoryError", "OSError"),
    ("PermissionError", "OSError"),
    ("HttpError", "OSError"),
    ("PostgresError", "Exception"),
    ("PatternError", "Exception"),
    ("TimeoutError", "OSError"),
    ("RuntimeError", "Exception"),
    ("RecursionError", "RuntimeError"),
    ("NotImplementedError", "RuntimeError"),
    ("StopIteration", "Exception"),
    ("SystemExit", "BaseException"),
    ("TypeError", "Exception"),
    ("ValueError", "Exception"),
    ("UnicodeError", "ValueError"),
    ("UnicodeDecodeError", "UnicodeError"),
    ("UnicodeEncodeError", "UnicodeError"),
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
    /// A call has to give the argument.
    pub required: bool,
}

/// Function signature known to the checker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FunctionSig {
    /// Parameters, aligned with the definition.
    pub params: Vec<ParamSig>,
    /// Return type. Unannotated functions return `Any`.
    pub return_type: Type,
}

/// Where a class comes from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Origin {
    /// The checked file, or a module that the checker does not read.
    #[default]
    Here,
    /// Another file of the project.
    File(PathBuf),
    /// Another file that still runs, so the class is not known yet.
    Pending,
}

impl Origin {
    /// Returns true for a class of another file.
    const fn is_file(&self) -> bool {
        matches!(self, Self::File(_))
    }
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
    /// Where the class comes from.
    pub origin: Origin,
    /// The file mentions the class only through other imports, so annotations cannot name it.
    pub hidden: bool,
    /// Declared fields.
    pub fields: Vec<FieldSig>,
    /// Decorated with `dataclass`.
    pub dataclass: bool,
    /// Names bound in the body, and fields assigned to objects of the class.
    pub members: HashSet<String>,
}

/// Declared field known to the checker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldSig {
    /// Field name.
    pub name: String,
    /// Field type.
    pub ty: Type,
    /// The constructor of a data class takes the field.
    pub init: bool,
    /// The constructor does not need a value for the field.
    pub default: bool,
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
    /// Names of types imported from `datetime`, such as `date` or `datetime.date`.
    pub native_types: HashMap<String, Type>,
    /// Names of the `dataclass` decorator.
    pub dataclass_names: HashSet<String>,
    /// Attributes that objects of unknown classes receive, or that `hasattr` asks for.
    pub loose_attrs: HashSet<String>,
    /// `setattr` writes fields whose names and objects are unknown.
    pub any_attrs: bool,
    /// Names that mean several classes from different files.
    pub ambiguous: HashSet<String>,
    /// Other files that the checked one can import.
    pub project: Option<Rc<Project>>,
    /// Path of the checked file.
    pub file: Option<PathBuf>,
    /// Package of the checked file, where its relative imports start.
    pub package: String,
}

impl TypeEnv {
    /// Resolves an annotation, or returns `None` when it is wrong.
    #[must_use]
    pub fn resolve(&self, annotation: &TypeExpr) -> Option<Type> {
        self.annotation(annotation).ok()
    }

    /// Resolves an annotation or explains what is wrong with it.
    fn annotation(&self, annotation: &TypeExpr) -> Result<Type, (String, Span)> {
        let span = annotation.span;
        let (name, args) = match &annotation.kind {
            TypeExprKind::Name(name) => {
                let unknown = || {
                    let hint = name.rsplit_once('.').map(|(module, name)| {
                        format!("; write `from {module} import {name}` and use `{name}`")
                    });
                    let hint = hint.unwrap_or_default();
                    (format!("unknown type `{name}`{hint}"), span)
                };
                return self.resolve_name(name).ok_or_else(unknown);
            }
            TypeExprKind::Union(members) => {
                let members: Result<Vec<_>, _> = members
                    .iter()
                    .map(|member| self.annotation(member))
                    .collect();
                return members.map(Type::union);
            }
            TypeExprKind::Ellipsis => {
                return Err(("`...` is only allowed in `tuple[T, ...]`".to_string(), span));
            }
            TypeExprKind::Generic { name, args } => (name.as_str(), args.as_slice()),
        };
        if let ("tuple", [item, rest]) = (name, args)
            && rest.kind == TypeExprKind::Ellipsis
        {
            return self.annotation(item).map(Type::tuple_all);
        }
        let types: Result<Vec<_>, _> = args.iter().map(|arg| self.annotation(arg)).collect();
        let mut types = types?.into_iter();
        match (name, types.len()) {
            ("list", 1) => Ok(Type::list_of(types.next().unwrap_or(Type::Any))),
            ("set", 1) => Ok(Type::set_of(types.next().unwrap_or(Type::Any))),
            ("dict", 2) => {
                let key = types.next().unwrap_or(Type::Any);
                Ok(Type::dict_of(key, types.next().unwrap_or(Type::Any)))
            }
            ("tuple", 1..) => Ok(Type::TupleOf(types.collect())),
            ("list" | "set" | "tuple", _) => Err((format!("`{name}[...]` takes one type"), span)),
            ("dict", _) => Err((
                "`dict[...]` takes a key type and a value type".to_string(),
                span,
            )),
            _ => Err((format!("`{name}` does not take types in brackets"), span)),
        }
    }

    /// Resolves the name of a type.
    #[must_use]
    pub fn resolve_name(&self, name: &str) -> Option<Type> {
        if let Some(ty) = Type::from_name(name) {
            return Some(ty);
        }
        if let Some(ty) = self.native_types.get(name) {
            return Some(ty.clone());
        }
        if let Some(class) = self.classes.get(name)
            && !class.hidden
        {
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
            // Another file may pass a type of `datetime` on.
            (Type::Class(class), Type::Moment(kind)) | (Type::Moment(kind), Type::Class(class))
                if class == kind.name() && self.classes.get(class).is_none_or(|sig| sig.opaque) =>
            {
                Flow::Cast
            }
            // Every type that the value may have must fit some expected type.
            (_, Type::Union(members)) => {
                worst(members.iter().map(|member| self.flow(expected, member)))
            }
            (Type::Union(members), _) => {
                let flows = members.iter().map(|member| self.flow(member, actual));
                flows.min().unwrap_or(Flow::Error)
            }
            (Type::List, Type::ListOf(_))
            | (Type::Set, Type::SetOf(_))
            | (Type::Dict, Type::DictOf(_))
            | (Type::Tuple, Type::TupleOf(_) | Type::TupleAll(_)) => Flow::Ok,
            (_, Type::Any)
            | (Type::ListOf(_), Type::List)
            | (Type::SetOf(_), Type::Set)
            | (Type::DictOf(_), Type::Dict)
            | (Type::TupleOf(_) | Type::TupleAll(_), Type::Tuple) => Flow::Cast,
            (Type::ListOf(expected), Type::ListOf(actual))
            | (Type::SetOf(expected), Type::SetOf(actual))
            | (Type::TupleAll(expected), Type::TupleAll(actual)) => self.flow(expected, actual),
            (Type::DictOf(expected), Type::DictOf(actual)) => self
                .flow(&expected.0, &actual.0)
                .max(self.flow(&expected.1, &actual.1)),
            (Type::TupleOf(expected), Type::TupleOf(actual)) if expected.len() == actual.len() => {
                let pairs = expected.iter().zip(actual);
                worst(pairs.map(|(expected, actual)| self.flow(expected, actual)))
            }
            (Type::TupleAll(expected), Type::TupleOf(actual)) => {
                worst(actual.iter().map(|actual| self.flow(expected, actual)))
            }
            // The length is not known.
            (Type::TupleOf(expected), Type::TupleAll(actual)) => {
                worst(expected.iter().map(|expected| self.flow(expected, actual))).max(Flow::Cast)
            }
            _ => Flow::Error,
        }
    }

    /// Returns the declared type of a field.
    fn field_type(&self, class: &str, field: &str) -> Option<&Type> {
        if self.ambiguous.contains(class) {
            return None;
        }
        let mut pending = vec![class];
        let mut seen = HashSet::new();
        while let Some(name) = pending.pop() {
            if !seen.insert(name) {
                continue;
            }
            let Some(sig) = self.classes.get(name) else {
                continue;
            };
            if let Some(found) = sig.fields.iter().find(|known| known.name == field) {
                return Some(&found.ty);
            }
            pending.extend(sig.bases.iter().rev().map(String::as_str));
        }
        None
    }

    /// Lists the constructor fields of a data class in order, or `None` when a base is unknown.
    fn init_fields(&self, class: &str, depth: usize) -> Option<Vec<FieldSig>> {
        let sig = self.classes.get(class)?;
        if sig.opaque || depth > 32 {
            return None;
        }
        let mut fields = Vec::new();
        for base in sig.bases.iter().rev() {
            for field in self.init_fields(base, depth + 1)? {
                merge_field(&mut fields, field);
            }
        }
        if sig.dataclass {
            for field in &sig.fields {
                merge_field(&mut fields, field.clone());
            }
        }
        Some(fields)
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

/// A field declared again keeps its place.
fn merge_field(fields: &mut Vec<FieldSig>, field: FieldSig) {
    if let Some(known) = fields.iter_mut().find(|known| known.name == field.name) {
        *known = field;
    } else {
        fields.push(field);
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
    elements: HashMap<Span, Type>,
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

    /// Returns the type to check before a value is put into a typed collection.
    #[must_use]
    pub fn element_check(&self, value: Span) -> Option<&Type> {
        self.elements.get(&value)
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
        }
        | StmtKind::Declare { name, annotation } = &stmt.kind
        {
            names
                .entry(name.clone())
                .or_insert_with(|| annotation.clone());
        }
    });
    names
}

/// Collects the fields that a class declares: name, type, and whether that is in its body.
///
/// `self.x: int = 1` inside a method declares a field too.
#[must_use]
pub fn class_fields(class: &ClassDef) -> Vec<(&str, &TypeExpr, bool)> {
    let mut fields: Vec<(&str, &TypeExpr, bool)> = Vec::new();
    for stmt in &class.body {
        match &stmt.kind {
            StmtKind::Assign {
                name,
                annotation: Some(annotation),
                ..
            }
            | StmtKind::Declare { name, annotation } => fields.push((name, annotation, true)),
            StmtKind::Function(function) => {
                let Some(receiver) = function.params.first() else {
                    continue;
                };
                walk_statements(&function.body, &mut |stmt| {
                    if let StmtKind::AssignAttr {
                        target,
                        name,
                        annotation: Some(annotation),
                        ..
                    } = &stmt.kind
                        && matches!(&target.kind, ExprKind::Name(name) if *name == receiver.name)
                    {
                        fields.push((name, annotation, false));
                    }
                });
            }
            _ => {}
        }
    }
    fields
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
            StmtKind::With { body, .. } => walk_statements(body, visit),
            StmtKind::While {
                body, else_body, ..
            }
            | StmtKind::For {
                body, else_body, ..
            } => {
                walk_statements(body, visit);
                walk_statements(else_body, visit);
            }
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
        StmtKind::Assign { name, .. }
        | StmtKind::Const { name, .. }
        | StmtKind::Declare { name, .. } => visit(name),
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

/// Name bound by `import module as alias`. `import app.users` binds `app`.
#[must_use]
pub fn import_binding<'a>(module: &'a str, alias: Option<&'a str>) -> &'a str {
    alias.unwrap_or_else(|| module.split('.').next().unwrap_or(module))
}

/// Types that the items of a target tuple receive from a value of type `ty`.
///
/// The item `*rest` receives a list of what is left.
fn target_parts(ty: &Type, items: &[Expr]) -> Vec<Type> {
    let star = items
        .iter()
        .position(|item| matches!(item.kind, ExprKind::Starred(_)));
    let Type::TupleOf(types) = ty else {
        let (item, rest) = (ty.element(), Type::list_of(ty.element()));
        let part = |expr: &Expr| match expr.kind {
            ExprKind::Starred(_) => rest.clone(),
            _ => item.clone(),
        };
        return items.iter().map(part).collect();
    };
    match star {
        None if types.len() == items.len() => types.clone(),
        Some(at) if types.len() + 1 >= items.len() => {
            let after = items.len() - 1 - at;
            let end = types.len() - after;
            let mut parts = types[..at].to_vec();
            parts.push(Type::list_of(Type::union(types[at..end].iter().cloned())));
            parts.extend_from_slice(&types[end..]);
            parts
        }
        _ => vec![Type::Any; items.len()],
    }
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
        ExprKind::Starred(inner) => target_names(inner, visit),
        _ => {}
    }
}

/// Parses and type-checks source.
#[must_use]
pub fn check_source(source: &str) -> CheckOutput {
    check_source_in(source, &TypeEnv::default())
}

/// Parses and type-checks source that can import files of a project.
#[must_use]
pub fn check_source_in(source: &str, env: &TypeEnv) -> CheckOutput {
    let parsed = parse(source);
    let mut diagnostics = parsed.diagnostics;
    if !diagnostics.has_errors() {
        let typed = check_module_in(&parsed.module, env);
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
    checker.share_attrs();
    let mut out = checker.out;
    if let Some(globals) = checker.scopes.into_iter().next() {
        out.env.globals = globals.names;
        out.env.dataclass_names = checker.dataclass_names;
    }
    out
}

#[derive(Default)]
struct Scope {
    names: HashMap<String, Binding>,
    /// Names declared `global` or `nonlocal`.
    outer: HashSet<String>,
    /// Names that the function assigns somewhere.
    assigned: HashSet<String>,
    is_class: bool,
}

struct Checker {
    scopes: Vec<Scope>,
    return_types: Vec<Option<Type>>,
    current_class: Option<String>,
    in_async: bool,
    facts: Facts,
    /// Names of the `dataclass` decorator.
    dataclass_names: HashSet<String>,
    /// `json` always means the module.
    json_module: bool,
    /// Uses of unknown attributes. A later line may still assign the field.
    missing: Vec<members::Missing>,
    /// Exceptions that the code around expects.
    caught: HashSet<String>,
    /// Module-level names that are assigned exactly once.
    single: HashSet<String>,
    /// Classes of the objects that such names hold.
    objects: HashMap<String, Type>,
    /// Names that functions write through `global` or `nonlocal`.
    shared: HashSet<String>,
    /// Module-level `const` names.
    constants: HashSet<String>,
    /// Signatures from this module whose name is bound exactly once.
    stable: HashSet<String>,
    /// Names bound exactly once, by importing a known class or function.
    imported: HashSet<String>,
    /// Attributes assigned to objects of classes from other files.
    written: HashSet<String>,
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
            facts: Facts::new(),
            dataclass_names: env.dataclass_names.clone(),
            json_module: false,
            missing: Vec::new(),
            caught: HashSet::new(),
            single: HashSet::new(),
            objects: HashMap::new(),
            shared: HashSet::new(),
            constants: env
                .globals
                .iter()
                .filter(|(_, binding)| binding.constant)
                .map(|(name, _)| name.clone())
                .collect(),
            stable: HashSet::new(),
            imported: HashSet::new(),
            written: HashSet::new(),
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
        shared_names(&module.body, &mut self.shared);
        let mut classes = Vec::new();
        let mut imports_json = false;
        let mut functions = Vec::new();
        self.json_module = counts.get("json") == Some(&1);
        walk_statements(&module.body, &mut |stmt| match &stmt.kind {
            StmtKind::Import { module, .. } if module == "json" => imports_json = true,
            StmtKind::Import { module, alias } => {
                let bound = alias.as_ref().unwrap_or(module);
                for kind in Moment::ALL {
                    if kind.module() == module {
                        let name = format!("{bound}.{}", kind.name());
                        let native = &mut self.out.env.native_types;
                        native.insert(name, Type::Moment(kind));
                    }
                }
            }
            StmtKind::Class(class) => classes.push(class),
            StmtKind::Const { name, .. } => {
                self.constants.insert(name.clone());
            }
            StmtKind::ImportFrom { module, names } => {
                for (name, alias) in names {
                    if module == "dataclasses" && name == "dataclass" {
                        let bound = alias.as_ref().unwrap_or(name).clone();
                        self.dataclass_names.insert(bound);
                        continue;
                    }
                    let env = &mut self.out.env;
                    let bound = alias.as_ref().unwrap_or(name).clone();
                    let native = Moment::ALL.into_iter();
                    let mut native =
                        native.filter(|kind| kind.module() == module && kind.name() == name);
                    if let Some(kind) = native.next() {
                        env.classes.remove(&bound);
                        env.native_types.insert(bound, Type::Moment(kind));
                        continue;
                    }
                    env.native_types.remove(&bound);
                    let once = counts.get(bound.as_str()) == Some(&1)
                        && !rebound.contains(bound.as_str())
                        && !self.shared.contains(&bound);
                    if let Some(sig) = self.declare_import(module, name, &bound, once) {
                        functions.push((bound, sig));
                    }
                }
            }
            _ => {}
        });
        self.json_module &= imports_json;
        for name in counts.keys() {
            self.out.env.functions.remove(*name);
        }
        self.out.env.functions.extend(functions);
        let mut names = HashMap::new();
        members::count_classes(&module.body, &mut names);
        for class in &classes {
            let mut sig = class_sig(class);
            // Another class of this name, or a decorator, may add anything.
            sig.opaque |= names.get(class.name.as_str()) != Some(&1)
                || counts.get(class.name.as_str()) != Some(&1)
                || !class.decorators.iter().all(|it| self.is_dataclass(it));
            self.out.env.native_types.remove(&class.name);
            for base in &mut sig.bases {
                let known = self.out.env.classes.get(base);
                if let Some(original) = known.and_then(|known| known.original.clone()) {
                    *base = original;
                }
            }
            let known = self.out.env.classes.insert(class.name.clone(), sig);
            // An object of another class with this name may reach the file.
            let file = self.out.env.file.as_ref();
            if known.is_some_and(
                |known| matches!(&known.origin, Origin::File(path) if Some(path) != file),
            ) {
                self.out.env.distrust(&class.name);
            }
            let prefix = format!("{}.", class.name);
            let functions = &mut self.out.env.functions;
            functions.retain(|name, _| !name.starts_with(&prefix));
        }
        for class in &classes {
            self.declare_fields(class);
        }
        for class in &classes {
            self.declare_constructor(class);
        }
        for class in &classes {
            let bound = members::bound_counts(&class.body);
            for item in &class.body {
                if let StmtKind::Function(function) = &item.kind
                    && function.decorators.is_empty()
                    && bound.get(function.name.as_str()) == Some(&1)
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
                StmtKind::Class(class) => (
                    &class.name,
                    class.decorators.iter().all(|it| self.is_dataclass(it)),
                ),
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
        let single = counts.iter().filter(|(name, count)| {
            **count == 1 && !rebound.contains(*name) && !self.shared.contains(**name)
        });
        self.single = single.map(|(name, _)| (*name).to_string()).collect();
        self.predeclare(&module.body);
        self.check_block(&module.body);
        self.report_missing();
    }

    fn declare_fields(&mut self, class: &ClassDef) {
        let dataclass = class.decorators.iter().any(|it| self.is_dataclass(it));
        let mut fields = Vec::new();
        for (name, annotation, in_body) in class_fields(class) {
            let Some(ty) = self.out.env.resolve(annotation) else {
                continue;
            };
            let init = in_body && !excluded_from_init(class, name);
            merge_field(
                &mut fields,
                FieldSig {
                    name: name.to_string(),
                    ty,
                    init,
                    default: members::has_default(class, name),
                },
            );
        }
        if let Some(sig) = self.out.env.classes.get_mut(&class.name) {
            sig.fields = fields;
            sig.dataclass = dataclass;
        }
    }

    /// Describes the constructor that `dataclass` writes. An own `__init__` replaces it later.
    fn declare_constructor(&mut self, class: &ClassDef) {
        let key = format!("{}.__init__", class.name);
        let without_init = class.decorators.iter().any(
            |it| matches!(&it.kind, ExprKind::Call { args, .. } if members::is_false(args, "init")),
        );
        if !self.out.env.classes[&class.name].dataclass || without_init {
            return;
        }
        let Some(fields) = self.out.env.init_fields(&class.name, 0) else {
            return;
        };
        let receiver = ParamSig {
            name: "self".to_string(),
            ty: Type::Class(class.name.clone()),
            kind: ParamKind::Normal,
            required: true,
        };
        let params = fields.into_iter().filter(|field| field.init);
        let params = params.map(|field| ParamSig {
            name: field.name,
            ty: field.ty,
            kind: ParamKind::Normal,
            required: !field.default,
        });
        let sig = FunctionSig {
            params: std::iter::once(receiver).chain(params).collect(),
            return_type: Type::None,
        };
        self.out.env.functions.insert(key, sig);
    }

    /// Returns true for `dataclass`, `dataclasses.dataclass`, and calls of them.
    fn is_dataclass(&self, decorator: &Expr) -> bool {
        match &decorator.kind {
            ExprKind::Name(name) => self.dataclass_names.contains(name),
            ExprKind::Attr { target, name } => {
                name == "dataclass"
                    && matches!(&target.kind, ExprKind::Name(module) if module == "dataclasses")
            }
            ExprKind::Call { callee, .. } => self.is_dataclass(callee),
            _ => false,
        }
    }

    /// Declares annotated names before the body, so earlier writes keep the contract too.
    fn predeclare(&mut self, body: &[Stmt]) {
        for (name, annotation) in declared_types(body) {
            if let Some(ty) = self.out.env.resolve(&annotation)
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
                required: param.default.is_none()
                    && matches!(param.kind, ParamKind::Normal | ParamKind::KeywordOnly),
            })
            .collect();
        let return_type = function
            .return_type
            .as_ref()
            .and_then(|ty| self.out.env.resolve(ty))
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
            .and_then(|ty| self.out.env.resolve(ty))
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
                        self.bind_target(target, &ty, false);
                    }
                }
            }
            StmtKind::AugAssign { target, op, value } => {
                let left = self.infer(target);
                let right = self.infer(value);
                self.reject_none_operands(target, *op, value);
                let result = binary_type(&left, *op, &right);
                match &target.kind {
                    ExprKind::Name(name) => self.check_store(name, &result, stmt.span),
                    ExprKind::Attr {
                        target: object,
                        name,
                    } => {
                        let class = self.out.expr_type(object.span);
                        self.check_field(&class, object, name, &result, stmt.span);
                    }
                    ExprKind::Index {
                        target: collection, ..
                    } => {
                        if let Type::ListOf(_) | Type::DictOf(_) =
                            self.out.expr_type(collection.span)
                        {
                            self.check_element(&left, &result, false, target.span, stmt.span);
                        }
                    }
                    _ => {}
                }
            }
            StmtKind::Function(function) => self.check_function(function),
            StmtKind::Class(class) => self.check_class(class),
            StmtKind::Declare { name, annotation } => {
                self.declare(name, annotation);
            }
            StmtKind::AssignAttr {
                target,
                name,
                annotation,
                value,
            } => {
                let object = self.infer(target);
                let actual = self.infer(value);
                self.reject_none(target);
                if let Some(annotation) = annotation {
                    self.resolve(annotation);
                }
                self.add_member(&object, name);
                self.check_field(&object, target, name, &actual, value.span);
            }
            StmtKind::AssignIndex {
                target,
                index,
                value,
            } => {
                let collection = self.infer(target);
                self.infer(index);
                self.infer(value);
                self.reject_none(target);
                let slice = matches!(index.kind, ExprKind::Slice { .. });
                match collection {
                    Type::ListOf(item) if !slice => self.expect_element(&item, value),
                    Type::DictOf(pair) => {
                        self.expect_element(&pair.0, index);
                        self.expect_element(&pair.1, value);
                    }
                    _ => {}
                }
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
                self.assume(condition, true);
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
                self.visit_import(&stmt.kind);
                bound_names(stmt, &mut |name| self.bind_dynamic(name));
            }
            StmtKind::Try {
                body,
                handlers,
                else_body,
                finally_body,
            } => {
                self.check_try(body, handlers, else_body, finally_body);
            }
            StmtKind::With {
                items,
                body,
                is_async,
            } => {
                if *is_async && !self.in_async {
                    self.error(
                        ErrorCode::TypeError,
                        "`async with` is only allowed inside `async def`",
                        stmt.span,
                    );
                }
                let caught = self.caught.clone();
                for (manager, target) in items {
                    self.infer(manager);
                    if let Some(target) = target {
                        self.bind_target(target, &Type::Any, false);
                    }
                    self.expect_raises(manager);
                }
                self.check_block(body);
                self.caught = caught;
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
                self.check_if(condition, then_body, elifs, else_body);
            }
            StmtKind::While {
                condition,
                body,
                else_body,
            } => self.check_while(condition, body, else_body),
            StmtKind::For {
                target,
                iter,
                body,
                else_body,
            } => self.check_for(stmt, (target, iter), body, else_body),
        }
    }

    /// Binds the names of a target that receives a value of type `ty`, and checks its other parts.
    ///
    /// `remember` keeps the type for names without annotation, as loops do.
    fn bind_target(&mut self, target: &Expr, ty: &Type, remember: bool) {
        match &target.kind {
            ExprKind::Name(name) => {
                self.check_store(name, ty, target.span);
                if remember && self.local(name).is_none_or(|binding| !binding.annotated) {
                    self.remember(name, ty.clone());
                }
            }
            ExprKind::Tuple(items) | ExprKind::List(items) => {
                for (item, part) in items.iter().zip(target_parts(ty, items)) {
                    self.bind_target(item, &part, remember);
                }
            }
            // The caller gives it the type of the list that it collects.
            ExprKind::Starred(inner) => self.bind_target(inner, ty, remember),
            ExprKind::Attr {
                target: object,
                name,
            } => {
                let object = self.infer(object);
                self.add_member(&object, name);
            }
            _ => {
                self.infer(target);
            }
        }
    }

    /// Infers what a loop over `iter` produces.
    fn infer_loop(&mut self, iter: &Expr) -> Type {
        let ty = self.infer(iter);
        self.reject_none(iter);
        self.loop_item(iter, &ty)
    }

    fn loop_item(&self, iter: &Expr, ty: &Type) -> Type {
        let ExprKind::Call { callee, args } = &iter.kind else {
            return ty.element();
        };
        let ExprKind::Name(name) = &callee.kind else {
            return ty.element();
        };
        if self.lookup(name).is_some() || !args.iter().all(|arg| matches!(arg, Arg::Positional(_)))
        {
            return ty.element();
        }
        let item = |arg: &Arg| {
            let expr = arg.expr();
            self.loop_item(expr, &self.out.expr_type(expr.span))
        };
        match (name.as_str(), args.as_slice()) {
            ("range", _) => Type::Int,
            ("reversed" | "iter", [values]) => item(values),
            ("enumerate", [values, ..]) => Type::TupleOf(vec![Type::Int, item(values)]),
            ("zip", [_, ..]) => Type::TupleOf(args.iter().map(item).collect()),
            _ => ty.element(),
        }
    }

    /// Checks a value that is put into a typed collection.
    fn expect_element(&mut self, expected: &Type, value: &Expr) {
        let actual = self.out.expr_type(value.span);
        let unproven = self.out.unproven.contains(&value.span);
        self.check_element(expected, &actual, unproven, value.span, value.span);
    }

    /// `key` is the span under which the compiler looks for the check.
    fn check_element(
        &mut self,
        expected: &Type,
        actual: &Type,
        unproven: bool,
        key: Span,
        span: Span,
    ) {
        match self.out.env.flow(expected, actual) {
            Flow::Error => self.error(
                ErrorCode::AssignMismatch,
                format!("the collection holds `{expected}`, found `{actual}`"),
                span,
            ),
            Flow::Ok if !unproven || expected.is_any() => {}
            Flow::Ok | Flow::Cast => {
                self.out.elements.insert(key, expected.clone());
            }
        }
    }

    /// Reports a use of a value that may be `None`.
    fn reject_none(&mut self, expr: &Expr) {
        let ty = self.out.expr_type(expr.span);
        if !ty.is_optional() {
            return;
        }
        let what = if let Some(path) = narrow::path(expr) {
            // One report for a variable is enough.
            self.facts.insert(path.clone(), ty.without_none());
            format!("`{path}`")
        } else {
            "this value".to_string()
        };
        self.error(
            ErrorCode::MaybeNone,
            format!("{what} may be `None`, its type is `{ty}`; check `is not None` first"),
            expr.span,
        );
    }

    fn reject_none_operands(&mut self, left: &Expr, op: BinaryOp, right: &Expr) {
        let (first, second) = match op {
            BinaryOp::Eq | BinaryOp::NotEq | BinaryOp::Is | BinaryOp::IsNot => (false, false),
            BinaryOp::In | BinaryOp::NotIn => (false, true),
            _ => (true, true),
        };
        if first {
            self.reject_none(left);
        }
        if second {
            self.reject_none(right);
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
        // Names of the body are not visible outside.
        let facts = self.facts.clone();
        self.predeclare(&class.body);
        self.check_block(&class.body);
        self.facts = facts;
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
        let assigned = members::bound_counts(&function.body).into_keys();
        self.scopes.push(Scope {
            assigned: assigned.map(str::to_string).collect(),
            ..Scope::default()
        });
        // The body runs later, when outer variables may hold something else.
        let facts = std::mem::take(&mut self.facts);
        let caught = std::mem::take(&mut self.caught);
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
        self.facts = facts;
        self.caught = caught;
        self.scopes.pop();
        self.current_class = class;
        self.bind_dynamic(&function.name);
    }

    fn check_assign(&mut self, name: &str, annotation: Option<&TypeExpr>, value: &Expr) {
        let actual = self.infer(value);
        if let Some(annotation) = annotation {
            let Some(declared) = self.declare(name, annotation) else {
                return;
            };
            self.reject_const(name, value.span);
            self.bind(name, declared, true);
        }
        self.check_store(name, &actual, value.span);
    }

    /// Checks an annotation of a name and returns its type.
    fn declare(&mut self, name: &str, annotation: &TypeExpr) -> Option<Type> {
        let declared = self.resolve(annotation)?;
        if let Some(existing) = self.local(name)
            && existing.annotated
            && (self.out.env.flow(&existing.ty, &declared) != Flow::Ok
                || self.out.env.flow(&declared, &existing.ty) != Flow::Ok)
        {
            let message = format!("annotated name `{name}` already has type `{}`", existing.ty);
            self.error(ErrorCode::RebindMismatch, message, annotation.span);
            return None;
        }
        Some(declared)
    }

    /// Checks a store into an attribute.
    fn check_field(&mut self, object: &Type, target: &Expr, name: &str, actual: &Type, span: Span) {
        self.forget_attr(name);
        let Type::Class(class) = object.without_none() else {
            return;
        };
        let Some(expected) = self.out.env.field_type(&class, name).cloned() else {
            return;
        };
        if self.out.env.flow(&expected, actual) == Flow::Error {
            self.error(
                ErrorCode::AssignMismatch,
                format!("field `{name}` of `{class}` is `{expected}`, found `{actual}`"),
                span,
            );
        } else if let Some(path) = narrow::path(target) {
            self.remember_store(&format!("{path}.{name}"), &expected, actual);
        }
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
                        actual, existing.ty
                    ),
                    span,
                );
            }
            self.remember_store(name, &existing.ty, actual);
            return;
        }
        self.bind_dynamic(name);
        self.remember_object(name, actual);
    }

    fn check_return(&mut self, value: Option<&Expr>, span: Span) {
        let actual = value.map_or(Type::None, |expr| self.infer(expr));
        if let Some(Some(expected)) = self.return_types.last().cloned()
            && self.out.env.flow(&expected, &actual) == Flow::Error
        {
            self.error(
                ErrorCode::ReturnMismatch,
                format!("expected return type `{expected}`, found `{actual}`"),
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

    /// Infers the elements of a literal and returns the type that covers them.
    fn infer_items<'a>(&mut self, span: Span, items: impl IntoIterator<Item = &'a Expr>) -> Type {
        let mut types = Vec::new();
        for item in items {
            let ty = self.infer(item);
            self.propagate(span, &[item]);
            if !types.contains(&ty) {
                types.push(ty);
            }
        }
        Type::union(types)
    }

    /// Type of a tuple display. `*items` of a known length are spliced in.
    fn tuple_type(&self, items: &[Expr]) -> Type {
        let mut types = Vec::new();
        let mut fixed = true;
        for item in items {
            let spliced = match &item.kind {
                ExprKind::Starred(inner) => match self.out.expr_type(inner.span) {
                    Type::TupleOf(parts) => Some(parts),
                    _ => None,
                },
                _ => Some(vec![self.out.expr_type(item.span)]),
            };
            if let Some(parts) = spliced {
                types.extend(parts);
            } else {
                fixed = false;
                types.push(self.out.expr_type(item.span));
            }
        }
        if fixed {
            Type::TupleOf(types)
        } else {
            Type::tuple_all(Type::union(types))
        }
    }

    /// Infers a dict display. `**mapping` adds the keys and values of its type.
    fn infer_dict(&mut self, span: Span, pairs: &[(Expr, Expr)]) -> Type {
        let (mut keys, mut values) = (Vec::new(), Vec::new());
        for (key, value) in pairs {
            let (key_type, value_type) = if matches!(key.kind, ExprKind::DictSpread) {
                let ty = self.infer(value);
                self.reject_none(value);
                self.propagate(span, &[value]);
                match ty {
                    Type::DictOf(pair) => (pair.0, pair.1),
                    _ => (Type::Any, Type::Any),
                }
            } else {
                let key_type = self.infer(key);
                let value_type = self.infer(value);
                self.propagate(span, &[key, value]);
                (key_type, value_type)
            };
            keys.push(key_type);
            values.push(value_type);
        }
        Type::dict_of(Type::union(keys), Type::union(values))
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
            ExprKind::Bytes(_) => Type::Bytes,
            ExprKind::Bool(_) => Type::Bool,
            ExprKind::None => Type::None,
            ExprKind::Name(name) => {
                if let Some(ty) = self.fact(name).cloned() {
                    self.out.unproven.insert(expr.span);
                    return ty;
                }
                if let Some(ty) = self.object(name).cloned() {
                    self.out.unproven.insert(expr.span);
                    return ty;
                }
                self.lookup(name).map_or(Type::Any, |binding| binding.ty)
            }
            ExprKind::List(items) => Type::list_of(self.infer_items(expr.span, items)),
            ExprKind::Set(items) => Type::set_of(self.infer_items(expr.span, items)),
            ExprKind::Tuple(items) => {
                self.infer_items(expr.span, items);
                self.tuple_type(items)
            }
            ExprKind::Dict(pairs) => self.infer_dict(expr.span, pairs),
            ExprKind::Starred(inner) => {
                // Used as an item, it stands for the elements of what it unpacks.
                let ty = self.infer(inner);
                self.reject_none(inner);
                self.propagate(expr.span, &[inner]);
                ty.element()
            }
            ExprKind::DictSpread => Type::Any,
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
                    (UnaryOp::Plus | UnaryOp::Minus, ty @ Type::Moment(Moment::Delta)) => ty,
                    _ => Type::Any,
                }
            }
            ExprKind::Binary { left, op, right } => {
                let left_type = self.infer(left);
                let right_type = self.infer(right);
                if !op.is_comparison() {
                    self.propagate(expr.span, &[left, right]);
                }
                self.reject_none_operands(left, *op, right);
                binary_type(&left_type, *op, &right_type)
            }
            ExprKind::Chain { first, rest } => {
                self.infer(first);
                self.infer_all(rest.iter().map(|(_, expr)| expr));
                Type::Bool
            }
            ExprKind::Logical { left, op, right } => {
                let left_type = self.infer(left);
                let and = *op == LogicalOp::And;
                let right_type = self.assuming(left, and, |this| this.infer(right));
                self.propagate(expr.span, &[left, right]);
                // `or` returns its left side only when that is true, so never `None`.
                let left_type = if and || left_type == Type::None {
                    left_type
                } else {
                    left_type.without_none()
                };
                Type::union([left_type, right_type])
            }
            ExprKind::IfElse {
                condition,
                then,
                otherwise,
            } => {
                self.infer(condition);
                let then_type = self.assuming(condition, true, |this| this.infer(then));
                let otherwise_type = self.assuming(condition, false, |this| this.infer(otherwise));
                self.propagate(expr.span, &[then, otherwise]);
                Type::union([then_type, otherwise_type])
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
                let facts = std::mem::take(&mut self.facts);
                self.infer(body);
                self.facts = facts;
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
                let facts = self.facts.clone();
                for clause in clauses {
                    let item = self.infer_loop(&clause.iter);
                    target_names(&clause.target, &mut |name| {
                        self.bind(name, Type::Any, false);
                    });
                    self.bind_target(&clause.target, &item, true);
                    for filter in &clause.filters {
                        self.infer(filter);
                        self.assume(filter, true);
                    }
                }
                let item = self.infer_items(expr.span, [&**element]);
                let mapped = value
                    .as_ref()
                    .map(|value| self.infer_items(expr.span, [&**value]));
                self.facts = facts;
                self.scopes.pop();
                match kind {
                    rsl_ast::ComprehensionKind::List => Type::list_of(item),
                    rsl_ast::ComprehensionKind::Set => Type::set_of(item),
                    rsl_ast::ComprehensionKind::Dict => {
                        Type::dict_of(item, mapped.unwrap_or(Type::Any))
                    }
                }
            }
            ExprKind::Call { callee, args } => self.infer_call(callee, args, expr.span),
            ExprKind::Index { target, index } => {
                let target_type = self.infer(target);
                self.infer(index);
                self.reject_none(target);
                let slice = matches!(index.kind, ExprKind::Slice { .. });
                match target_type {
                    Type::Str => Type::Str,
                    Type::Bytes if slice => Type::Bytes,
                    Type::Bytes => Type::Int,
                    Type::List | Type::ListOf(_) | Type::Tuple | Type::TupleAll(_) if slice => {
                        self.propagate(expr.span, &[target]);
                        target_type
                    }
                    Type::TupleOf(_) if slice => Type::Tuple,
                    Type::TupleOf(types) => {
                        self.out.unproven.insert(expr.span);
                        match index.kind {
                            ExprKind::Int(index) => usize::try_from(index)
                                .ok()
                                .and_then(|index| types.get(index).cloned())
                                .unwrap_or(Type::Any),
                            _ => Type::union(types),
                        }
                    }
                    Type::ListOf(item) | Type::TupleAll(item) => {
                        // Code without annotations may have changed the collection.
                        self.out.unproven.insert(expr.span);
                        *item
                    }
                    Type::DictOf(pair) => {
                        self.out.unproven.insert(expr.span);
                        pair.1
                    }
                    _ => Type::Any,
                }
            }
            ExprKind::Attr { target, name } => {
                let object = self.infer(target);
                self.reject_none(target);
                if let Some(ty) = self.native_type(target) {
                    return self.static_attr(&ty, name, expr.span);
                }
                let declared = match object.without_none() {
                    Type::Class(class) => self.out.env.field_type(&class, name).cloned(),
                    Type::Moment(kind) => {
                        if let Some(ty) = native::find(native::fields(kind), name) {
                            return ty;
                        }
                        None
                    }
                    _ => None,
                };
                let Some(declared) = declared else {
                    self.check_attr(&object.without_none(), name, expr.span);
                    return Type::Any;
                };
                // A subclass may declare the field with another type.
                self.out.unproven.insert(expr.span);
                let known = narrow::path(expr).and_then(|path| self.fact(&path).cloned());
                known.unwrap_or(declared)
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
                if let Some(ty) = self.native_type(callee) {
                    return ty;
                }
                let shadowed = self.scopes[1..]
                    .iter()
                    .any(|scope| scope.names.contains_key(name));
                if shadowed {
                    return Type::Any;
                }
                if let Some(class) = self.class_named(name) {
                    if let Some((_, sig)) = self.out.env.method(&class, "__init__") {
                        self.check_args(name, args, &sig, 1, span);
                    }
                    if !self.stable.contains(name) {
                        self.out.unproven.insert(span);
                    }
                    return Type::Class(class);
                }
                if let Some(sig) = self.out.env.functions.get(name).cloned() {
                    self.check_args(name, args, &sig, 0, span);
                    if !self.stable.contains(name) {
                        self.out.unproven.insert(span);
                    }
                    return sig.return_type;
                }
                if self.lookup(name).is_none() {
                    self.note_attr_call(name, args);
                    let item = || match args {
                        [Arg::Positional(values)] => {
                            self.loop_item(values, &self.out.expr_type(values.span))
                        }
                        _ => Type::Any,
                    };
                    return match name.as_str() {
                        "list" | "sorted" => Type::list_of(item()),
                        "set" => Type::set_of(item()),
                        "tuple" => Type::tuple_all(item()),
                        _ => builtin_return(name),
                    };
                }
            }
            ExprKind::Attr { target, name } => {
                self.infer(callee);
                if let Some(ty) = self.native_type(callee) {
                    return ty;
                }
                if let Some(ty) = self.native_type(target) {
                    return native::find(native::statics(&ty), name).unwrap_or(Type::Any);
                }
                let target_type = self.out.expr_type(target.span).without_none();
                if let Some(ty) = self.builtin_call(target, &target_type, name, args, span) {
                    return ty;
                }
                // `json.loads(text, User)` returns `User`.
                if let (ExprKind::Name(module), "loads", [_, Arg::Positional(kind)]) =
                    (&target.kind, name.as_str(), args)
                    && module == "json"
                    && self.json_module
                    && !self.scopes[1..]
                        .iter()
                        .any(|scope| scope.names.contains_key(module))
                {
                    self.out.unproven.insert(span);
                    return self.type_value(kind).unwrap_or(Type::Any);
                }
                if let Type::Class(class) = target_type
                    && let Some((owner, sig)) = self.out.env.method(&class, name)
                {
                    self.check_args(&format!("{owner}.{name}"), args, &sig, 1, span);
                    // A subclass may override the method, so the result is not proven.
                    self.out.unproven.insert(span);
                    return sig.return_type;
                }
            }
            _ => {
                self.infer(callee);
            }
        }
        Type::Any
    }

    /// Type that a name such as `date` or `datetime.date` means, also `bytes`.
    fn native_type(&self, expr: &Expr) -> Option<Type> {
        let path = narrow::path(expr)?;
        let root = path.split('.').next().unwrap_or(&path);
        if path == "bytes" && self.lookup("bytes").is_none() {
            return Some(Type::Bytes);
        }
        let shadowed = self.scopes[1..]
            .iter()
            .any(|scope| scope.names.contains_key(root) || scope.assigned.contains(root));
        if shadowed || !self.single.contains(root) {
            return None;
        }
        self.out.env.native_types.get(&path).cloned()
    }

    /// Infers `datetime.now`, and reports names that the type does not have.
    fn static_attr(&mut self, ty: &Type, name: &str, span: Span) -> Type {
        let mut known = native::statics(ty)
            .iter()
            .chain(native::methods(ty).unwrap_or_default());
        let dunder = name.starts_with("__");
        if dunder || known.any(|(known, _)| *known == name) {
            // A call gives the type, a constant has it.
            let constant = matches!(name, "max" | "min" | "utc");
            let found = native::find(native::statics(ty), name).filter(|_| constant);
            return found.unwrap_or(Type::Any);
        }
        let field = matches!(ty, Type::Moment(kind)
            if native::find(native::fields(*kind), name).is_some());
        if !field && !self.caught.contains("AttributeError") {
            let message = format!("type `{ty}` has no attribute `{name}`");
            self.error(ErrorCode::UnknownAttribute, message, span);
        }
        Type::Any
    }

    /// Original name of the class that a module-level name always means.
    fn class_named(&self, name: &str) -> Option<String> {
        let fixed = self.stable.contains(name) || self.imported.contains(name);
        if !fixed || self.out.env.functions.contains_key(name) {
            return None;
        }
        let sig = self.out.env.classes.get(name)?;
        Some(sig.original.clone().unwrap_or_else(|| name.to_string()))
    }

    /// Reads an expression that names a type, such as `list[User]`.
    fn type_value(&self, expr: &Expr) -> Option<Type> {
        let all = |items: &[Expr]| -> Option<Vec<Type>> {
            items.iter().map(|item| self.type_value(item)).collect()
        };
        match &expr.kind {
            ExprKind::None => Some(Type::None),
            ExprKind::Name(_) | ExprKind::Attr { .. } if let Some(ty) = self.native_type(expr) => {
                Some(ty)
            }
            ExprKind::Name(name) if self.out.env.classes.contains_key(name) => {
                self.class_named(name).map(Type::Class)
            }
            ExprKind::Name(name) if self.lookup(name).is_none() => Type::from_name(name),
            ExprKind::Binary { op, left, right } if *op == BinaryOp::BitOr => Some(Type::union([
                self.type_value(left)?,
                self.type_value(right)?,
            ])),
            ExprKind::Index { target, index } => {
                let ExprKind::Name(base) = &target.kind else {
                    return None;
                };
                let mut args = match &index.kind {
                    ExprKind::Tuple(items) => all(items)?,
                    _ => vec![self.type_value(index)?],
                };
                match (base.as_str(), args.len()) {
                    ("list", 1) => args.pop().map(Type::list_of),
                    ("set", 1) => args.pop().map(Type::set_of),
                    ("tuple", _) => Some(Type::TupleOf(args)),
                    ("dict", 2) => {
                        let value = args.pop()?;
                        args.pop().map(|key| Type::dict_of(key, value))
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// Checks a call of a method of a builtin type.
    fn builtin_call(
        &mut self,
        target: &Expr,
        target_type: &Type,
        name: &str,
        args: &[Arg],
        span: Span,
    ) -> Option<Type> {
        let native = matches!(target_type, Type::Bytes | Type::Moment(_));
        if !native && !args.iter().all(|arg| matches!(arg, Arg::Positional(_))) {
            return None;
        }
        let types: Vec<Type> = args
            .iter()
            .map(|arg| self.out.expr_type(arg.expr().span))
            .collect();
        let sig = builtin_method(target_type, name, &types)?;
        for (param, arg) in sig.params.iter().zip(args) {
            self.expect_element(param, arg.expr());
        }
        if matches!(name, "pop" | "get" | "setdefault") {
            self.out.unproven.insert(span);
        } else {
            self.propagate(span, &[target]);
        }
        Some(sig.returns)
    }

    fn check_args(&mut self, name: &str, args: &[Arg], sig: &FunctionSig, skip: usize, span: Span) {
        self.check_arg_count(name, args, sig, skip, span);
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
                format!("{what} expects `{expected}`, found `{actual}`"),
                span,
            );
        }
    }

    fn resolve(&mut self, annotation: &TypeExpr) -> Option<Type> {
        match self.out.env.annotation(annotation) {
            Ok(ty) => Some(ty),
            Err((message, span)) => {
                self.error(ErrorCode::UnknownType, message, span);
                None
            }
        }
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
        self.forget(name);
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

/// Returns true for `name: T = field(init=False)`.
fn excluded_from_init(class: &ClassDef, field: &str) -> bool {
    matches!(
        members::field_value(class, field).map(|value| &value.kind),
        Some(ExprKind::Call { args, .. }) if members::is_false(args, "init")
    )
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
    let names = members::bound_counts(&class.body).into_keys();
    sig.members = names.map(str::to_string).collect();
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

fn binary_type(left: &Type, op: BinaryOp, right: &Type) -> Type {
    if op.is_comparison() {
        return Type::Bool;
    }
    if let Some(ty) = native::binary(left, op, right) {
        return ty;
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
        BinaryOp::Add => match (left, right) {
            (Type::Str, Type::Str) => Type::Str,
            (Type::ListOf(left), Type::ListOf(right)) => {
                Type::list_of(Type::union([(**left).clone(), (**right).clone()]))
            }
            (Type::List | Type::ListOf(_), Type::List | Type::ListOf(_)) => Type::List,
            (Type::TupleOf(left), Type::TupleOf(right)) => {
                Type::TupleOf(left.iter().chain(right).cloned().collect())
            }
            (
                Type::Tuple | Type::TupleOf(_) | Type::TupleAll(_),
                Type::Tuple | Type::TupleOf(_) | Type::TupleAll(_),
            ) => Type::Tuple,
            _ => Type::Any,
        },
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
mod tests;
