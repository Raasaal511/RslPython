//! Name analysis: which names a scope binds and which its nested functions use.

use std::collections::HashSet;

use rsl_ast::{
    Expr, ExprKind, FormatPart, FunctionDef, Param, Stmt, StmtKind, TypeExpr, TypeExprKind,
};
use rsl_types::{bound_names, class_fields, walk_statements};

/// Names declared or bound directly in a scope.
#[derive(Default)]
pub struct Bindings {
    /// Bound names in first-seen order.
    pub locals: Vec<String>,
    /// Names declared `global`.
    pub globals: HashSet<String>,
    /// Names declared `nonlocal`.
    pub nonlocals: HashSet<String>,
}

/// Collects the bindings of a body without entering nested functions or classes.
pub fn bindings(body: &[Stmt]) -> Bindings {
    let mut out = Bindings::default();
    let mut seen = HashSet::new();
    walk_statements(body, &mut |stmt| {
        match &stmt.kind {
            StmtKind::Global(names) => out.globals.extend(names.iter().cloned()),
            StmtKind::Nonlocal(names) => out.nonlocals.extend(names.iter().cloned()),
            _ => {}
        }
        bound_names(stmt, &mut |name| {
            if seen.insert(name.to_string()) {
                out.locals.push(name.to_string());
            }
        });
    });
    out.locals
        .retain(|name| !out.globals.contains(name) && !out.nonlocals.contains(name));
    out
}

/// Names that functions nested in `body` may read or write in the enclosing scope.
///
/// The result may contain extra names. They only cost a cell, never correctness.
pub fn captured(body: &[Stmt]) -> HashSet<String> {
    let mut out = HashSet::new();
    walk_statements(body, &mut |stmt| captured_by_stmt(stmt, &mut out));
    out
}

fn captured_by_stmt(stmt: &Stmt, out: &mut HashSet<String>) {
    match &stmt.kind {
        StmtKind::Function(function) => {
            function_frees(function, out);
            // `sewn` looks up the classes of a signature by name.
            let params = function.params.iter();
            let annotations = params.filter_map(|param| param.annotation.as_ref());
            for annotation in annotations.chain(&function.return_type) {
                type_names(annotation, out);
            }
        }
        StmtKind::Class(class) => {
            // Reading JSON into the class looks up the classes of its fields by name.
            for (_, annotation, _) in class_fields(class) {
                type_names(annotation, out);
            }
            walk_statements(&class.body, &mut |stmt| captured_by_stmt(stmt, out));
        }
        _ => {}
    }
    statement_exprs(stmt, &mut |expr| captured_by_expr(expr, out));
}

fn type_names(annotation: &TypeExpr, out: &mut HashSet<String>) {
    match &annotation.kind {
        TypeExprKind::Name(name) => {
            out.insert(name.clone());
        }
        TypeExprKind::Generic { args, .. } | TypeExprKind::Union(args) => {
            for arg in args {
                type_names(arg, out);
            }
        }
        TypeExprKind::Ellipsis => {}
    }
}

/// Finds lambdas inside an expression of the current scope.
pub fn captured_by_expr(expr: &Expr, out: &mut HashSet<String>) {
    if let ExprKind::Lambda { params, body } = &expr.kind {
        let mut used = HashSet::new();
        used_in_expr(body, &mut used);
        subtract_params(&mut used, params);
        out.extend(used);
    }
    children(expr, &mut |child| captured_by_expr(child, out));
}

fn function_frees(function: &FunctionDef, out: &mut HashSet<String>) {
    let mut used = HashSet::new();
    used_in_body(&function.body, &mut used);
    let scope = bindings(&function.body);
    for name in &scope.locals {
        used.remove(name);
    }
    subtract_params(&mut used, &function.params);
    used.extend(scope.nonlocals);
    used.extend(scope.globals);
    out.extend(used);
}

fn subtract_params(used: &mut HashSet<String>, params: &[Param]) {
    for param in params {
        used.remove(&param.name);
    }
}

fn used_in_body(body: &[Stmt], out: &mut HashSet<String>) {
    walk_statements(body, &mut |stmt| {
        match &stmt.kind {
            StmtKind::Function(function) => used_in_body(&function.body, out),
            StmtKind::Class(class) => used_in_body(&class.body, out),
            StmtKind::Nonlocal(names) | StmtKind::Global(names) => {
                out.extend(names.iter().cloned());
            }
            _ => {}
        }
        statement_exprs(stmt, &mut |expr| used_in_expr(expr, out));
    });
}

fn used_in_expr(expr: &Expr, out: &mut HashSet<String>) {
    if let ExprKind::Name(name) = &expr.kind {
        out.insert(name.clone());
    }
    children(expr, &mut |child| used_in_expr(child, out));
}

/// Visits the expressions that belong to a statement itself, not to its nested blocks.
fn statement_exprs<'a>(stmt: &'a Stmt, visit: &mut impl FnMut(&'a Expr)) {
    match &stmt.kind {
        StmtKind::Expr(expr)
        | StmtKind::Assign { value: expr, .. }
        | StmtKind::Const { value: expr, .. }
        | StmtKind::Return(Some(expr))
        | StmtKind::Raise(Some(expr))
        | StmtKind::While {
            condition: expr, ..
        } => visit(expr),
        StmtKind::Unpack { targets, value } => {
            targets.iter().for_each(&mut *visit);
            visit(value);
        }
        StmtKind::AugAssign { target, value, .. }
        | StmtKind::AssignAttr { target, value, .. }
        | StmtKind::For {
            target,
            iter: value,
            ..
        } => {
            visit(target);
            visit(value);
        }
        StmtKind::AssignIndex {
            target,
            index,
            value,
        } => {
            visit(target);
            visit(index);
            visit(value);
        }
        StmtKind::Delete(targets) => targets.iter().for_each(visit),
        StmtKind::Assert { condition, message } => {
            visit(condition);
            message.iter().for_each(visit);
        }
        StmtKind::If {
            condition, elifs, ..
        } => {
            visit(condition);
            for (condition, _) in elifs {
                visit(condition);
            }
        }
        StmtKind::With { items, .. } => {
            for (manager, target) in items {
                visit(manager);
                target.iter().for_each(&mut *visit);
            }
        }
        StmtKind::Try { handlers, .. } => handlers
            .iter()
            .filter_map(|handler| handler.kind.as_ref())
            .for_each(visit),
        StmtKind::Function(function) => {
            function.decorators.iter().for_each(&mut *visit);
            function
                .params
                .iter()
                .filter_map(|param| param.default.as_ref())
                .for_each(visit);
        }
        StmtKind::Class(class) => class.bases.iter().chain(&class.decorators).for_each(visit),
        StmtKind::Return(None)
        | StmtKind::Raise(None)
        | StmtKind::Global(_)
        | StmtKind::Nonlocal(_)
        | StmtKind::Declare { .. }
        | StmtKind::Pass
        | StmtKind::Break
        | StmtKind::Continue
        | StmtKind::Import { .. }
        | StmtKind::ImportFrom { .. } => {}
    }
}

fn children<'a>(expr: &'a Expr, visit: &mut impl FnMut(&'a Expr)) {
    match &expr.kind {
        ExprKind::Int(_)
        | ExprKind::BigInt(_)
        | ExprKind::Float(_)
        | ExprKind::String(_)
        | ExprKind::Bytes(_)
        | ExprKind::Bool(_)
        | ExprKind::None
        | ExprKind::Name(_)
        | ExprKind::DictSpread => {}
        ExprKind::List(items) | ExprKind::Tuple(items) | ExprKind::Set(items) => {
            items.iter().for_each(visit);
        }
        ExprKind::Dict(pairs) => {
            for (key, value) in pairs {
                visit(key);
                visit(value);
            }
        }
        ExprKind::Starred(inner) => visit(inner),
        ExprKind::Slice { lower, upper, step } => {
            for bound in [lower, upper, step].into_iter().flatten() {
                visit(bound);
            }
        }
        ExprKind::Lambda { params, body } => {
            params
                .iter()
                .filter_map(|param| param.default.as_ref())
                .for_each(&mut *visit);
            visit(body);
        }
        ExprKind::IfElse {
            condition,
            then,
            otherwise,
        } => {
            visit(condition);
            visit(then);
            visit(otherwise);
        }
        ExprKind::Comprehension {
            element,
            value,
            clauses,
            ..
        } => {
            visit(element);
            if let Some(value) = value {
                visit(value);
            }
            for clause in clauses {
                visit(&clause.target);
                visit(&clause.iter);
                clause.filters.iter().for_each(&mut *visit);
            }
        }
        ExprKind::Chain { first, rest } => {
            visit(first);
            for (_, expr) in rest {
                visit(expr);
            }
        }
        ExprKind::Format(parts) => {
            for part in parts {
                if let FormatPart::Value { expr, .. } = part {
                    visit(expr);
                }
            }
        }
        ExprKind::Unary { expr, .. }
        | ExprKind::Await(expr)
        | ExprKind::Attr { target: expr, .. } => {
            visit(expr);
        }
        ExprKind::Binary { left, right, .. } | ExprKind::Logical { left, right, .. } => {
            visit(left);
            visit(right);
        }
        ExprKind::Call { callee, args } => {
            visit(callee);
            for arg in args {
                visit(arg.expr());
            }
        }
        ExprKind::Index { target, index } => {
            visit(target);
            visit(index);
        }
    }
}
