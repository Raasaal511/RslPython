//! What is known about a variable at one point of the program, beyond its annotation.
//!
//! After `if x is None: return`, a name declared `str | None` holds a string. Such knowledge
//! only decides which errors are reported. The value still gets a runtime check when it enters a
//! typed name, so a wrong guess can never break the contract of another name.

use std::collections::{HashMap, HashSet};

use rsl_ast::{Arg, BinaryOp, Expr, ExprKind, LogicalOp, Stmt, StmtKind, UnaryOp};

use crate::{Checker, Flow, Moment, Type, bound_names, walk_statements};

/// Known types of names in the function that is being checked.
pub type Facts = HashMap<String, Type>;

/// Text of a variable or of a field reached through one, such as `user.address`.
pub fn path(expr: &Expr) -> Option<String> {
    match &expr.kind {
        ExprKind::Name(name) => Some(name.clone()),
        ExprKind::Attr { target, name } => Some(format!("{}.{name}", path(target)?)),
        _ => None,
    }
}

/// Returns true when a block never continues with the statement behind it.
fn terminates(body: &[Stmt]) -> bool {
    body.last().is_some_and(|stmt| match &stmt.kind {
        StmtKind::Return(_) | StmtKind::Raise(_) | StmtKind::Break | StmtKind::Continue => true,
        StmtKind::If {
            then_body,
            elifs,
            else_body,
            ..
        } => {
            terminates(then_body)
                && elifs.iter().all(|(_, body)| terminates(body))
                && terminates(else_body)
        }
        _ => false,
    })
}

/// Keeps what holds on every path.
fn merge(paths: Vec<Facts>) -> Facts {
    let mut paths = paths.into_iter();
    let mut merged = paths.next().unwrap_or_default();
    for path in paths {
        merged.retain(|name, ty| {
            let Some(other) = path.get(name) else {
                return false;
            };
            *ty = Type::union([ty.clone(), other.clone()]);
            !ty.is_any()
        });
    }
    merged
}

/// Collects names that any function declares `global` or `nonlocal`.
pub fn shared_names(body: &[Stmt], names: &mut HashSet<String>) {
    walk_statements(body, &mut |stmt| match &stmt.kind {
        StmtKind::Global(shared) | StmtKind::Nonlocal(shared) => {
            names.extend(shared.iter().cloned());
        }
        StmtKind::Function(function) => shared_names(&function.body, names),
        StmtKind::Class(class) => shared_names(&class.body, names),
        _ => {}
    });
}

impl Checker {
    /// Type of a name right now, when more is known than its declaration says.
    pub(crate) fn fact(&self, name: &str) -> Option<&Type> {
        self.facts.get(name)
    }

    /// Remembers the type of the value that a name holds now.
    pub(crate) fn remember(&mut self, name: &str, ty: Type) {
        // Any call may change a field or a name that functions write through `global` or
        // `nonlocal`, so a `None` there may be gone at any time.
        let volatile = self.shared.contains(name) || name.contains('.');
        self.forget(name);
        if !(ty.is_any() || volatile && ty.members().contains(&Type::None)) {
            self.facts.insert(name.to_string(), ty);
        }
    }

    /// Forgets a name and the fields reached through it.
    pub(crate) fn forget(&mut self, name: &str) {
        self.facts.retain(|known, _| {
            let rest = known.strip_prefix(name);
            !rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
        });
    }

    /// Forgets a field of every object, because two names may mean the same one.
    pub(crate) fn forget_attr(&mut self, attr: &str) {
        self.facts
            .retain(|known, _| !known.split('.').skip(1).any(|part| part == attr));
    }

    /// Remembers which part of a declared `A | B` was stored.
    pub(crate) fn remember_store(&mut self, name: &str, declared: &Type, actual: &Type) {
        let known = if matches!(declared, Type::Union(_)) && !actual.is_any() {
            let fits = |member: &&Type| {
                let mut parts = actual.members().iter();
                parts.any(|part| self.out.env.flow(member, part) != Flow::Error)
            };
            Type::union(declared.members().iter().filter(fits).cloned())
        } else {
            Type::Any
        };
        self.remember(name, known);
    }

    /// Forgets names that a block may assign.
    fn forget_assigned(&mut self, body: &[Stmt]) {
        walk_statements(body, &mut |stmt| {
            bound_names(stmt, &mut |name| self.forget(name));
            match &stmt.kind {
                StmtKind::AssignAttr { name, .. } => self.forget_attr(name),
                StmtKind::AugAssign { target, .. } => {
                    if let ExprKind::Attr { name, .. } = &target.kind {
                        self.forget_attr(name);
                    }
                }
                _ => {}
            }
        });
    }

    /// Checks the code that runs only when `condition` is `truth`, and then forgets the condition.
    pub(crate) fn assuming<T>(
        &mut self,
        condition: &Expr,
        truth: bool,
        check: impl FnOnce(&mut Self) -> T,
    ) -> T {
        let saved = self.facts.clone();
        self.assume(condition, truth);
        let result = check(self);
        self.facts = saved;
        result
    }

    /// Adds what follows from a condition that turned out to be `truth`.
    pub(crate) fn assume(&mut self, condition: &Expr, truth: bool) {
        match &condition.kind {
            ExprKind::Name(_) | ExprKind::Attr { .. } if truth => self.assume_some(condition),
            ExprKind::Unary {
                op: UnaryOp::Not,
                expr,
            } => self.assume(expr, !truth),
            ExprKind::Logical { left, op, right } if truth == (*op == LogicalOp::And) => {
                self.assume(left, truth);
                self.assume(right, truth);
            }
            ExprKind::Binary { left, op, right } => {
                if !matches!(right.kind, ExprKind::None) {
                    return;
                }
                let is_none = match op {
                    BinaryOp::Is | BinaryOp::Eq => truth,
                    BinaryOp::IsNot | BinaryOp::NotEq => !truth,
                    _ => return,
                };
                if !is_none {
                    self.assume_some(left);
                } else if self.known(left).is_optional()
                    && let Some(path) = path(left)
                {
                    self.remember(&path, Type::None);
                }
            }
            ExprKind::Call { callee, args } => {
                if let ExprKind::Name(function) = &callee.kind
                    && function == "isinstance"
                    && self.lookup(function).is_none()
                    && let [Arg::Positional(value), Arg::Positional(class)] = args.as_slice()
                {
                    self.assume_instance(value, class, truth);
                }
            }
            _ => {}
        }
    }

    /// Type of an expression that was inferred already, with what is known by now.
    fn known(&self, expr: &Expr) -> Type {
        let fact = path(expr).and_then(|path| self.fact(&path).cloned());
        fact.unwrap_or_else(|| self.out.expr_type(expr.span))
    }

    fn assume_some(&mut self, expr: &Expr) {
        let known = self.known(expr);
        let Some(path) = path(expr) else {
            return;
        };
        if known == Type::None {
            // This code cannot run. A type without values fits everywhere.
            self.remember(&path, Type::union([]));
        } else if known.is_optional() {
            self.facts.insert(path, known.without_none());
        }
    }

    fn assume_instance(&mut self, expr: &Expr, class: &Expr, truth: bool) {
        let known = self.known(expr);
        let Some(path) = path(expr) else {
            return;
        };
        let class = match &class.kind {
            ExprKind::Name(name) => self.out.env.resolve_name(name),
            _ => self.native_type(class),
        };
        if let Type::Class(_) = known {
            let fits =
                |expected: &Type, actual: &Type| self.out.env.flow(expected, actual) == Flow::Ok;
            let wider = class.as_ref().is_some_and(|class| fits(class, &known));
            if truth && !wider {
                // Nothing is known about an object of a class that is unknown here.
                let narrower = class.filter(|class| fits(&known, class));
                self.remember(&path, narrower.unwrap_or_else(|| Type::union([])));
            }
            return;
        }
        let (Type::Union(members), Some(class)) = (&known, class) else {
            return;
        };
        let keeps = |member: &&Type| {
            let flow = match (&class, member) {
                (Type::Int, Type::Bool)
                | (Type::Moment(Moment::Date), Type::Moment(Moment::DateTime)) => Flow::Ok,
                _ => self.out.env.flow(&class, member),
            };
            flow == Flow::Cast || truth == (flow == Flow::Ok)
        };
        let left = Type::union(members.iter().filter(keeps).cloned());
        self.remember(&path, left);
    }

    pub(crate) fn check_if(
        &mut self,
        condition: &Expr,
        then_body: &[Stmt],
        elifs: &[(Expr, Vec<Stmt>)],
        else_body: &[Stmt],
    ) {
        let mut paths = Vec::new();
        let first = std::iter::once((condition, then_body));
        for (condition, body) in first.chain(elifs.iter().map(|(it, body)| (it, body.as_slice()))) {
            self.infer(condition);
            let before = self.facts.clone();
            self.assume(condition, true);
            self.check_block(body);
            let after = std::mem::replace(&mut self.facts, before);
            if !terminates(body) {
                paths.push(after);
            }
            self.assume(condition, false);
        }
        self.check_block(else_body);
        if !terminates(else_body) {
            paths.push(std::mem::take(&mut self.facts));
        }
        self.facts = merge(paths);
    }

    pub(crate) fn check_while(&mut self, condition: &Expr, body: &[Stmt], else_body: &[Stmt]) {
        self.forget_assigned(body);
        self.infer(condition);
        self.assuming(condition, true, |this| this.check_block(body));
        let left = self.facts.clone();
        // The `else` block runs when the condition fails, and `break` skips it.
        self.assume(condition, false);
        self.check_block(else_body);
        self.finish_loop(left, body, else_body);
    }

    pub(crate) fn check_for(
        &mut self,
        stmt: &Stmt,
        (target, iter): (&Expr, &Expr),
        body: &[Stmt],
        else_body: &[Stmt],
    ) {
        let item = self.infer_loop(iter);
        self.forget_assigned(std::slice::from_ref(stmt));
        let left = self.facts.clone();
        self.bind_target(target, &item, true);
        self.check_block(body);
        self.facts.clone_from(&left);
        self.check_block(else_body);
        self.finish_loop(left, body, else_body);
    }

    /// Merges what holds after the `else` block with what held when `break` left the loop.
    ///
    /// `left` is what is known where the loop starts, which is all that `break` keeps.
    fn finish_loop(&mut self, left: Facts, body: &[Stmt], else_body: &[Stmt]) {
        let mut breaks = false;
        walk_statements(body, &mut |stmt| {
            breaks |= matches!(stmt.kind, StmtKind::Break);
        });
        let ended = (!terminates(else_body)).then(|| std::mem::take(&mut self.facts));
        self.facts = merge(breaks.then_some(left).into_iter().chain(ended).collect());
    }

    pub(crate) fn check_try(
        &mut self,
        body: &[Stmt],
        handlers: &[rsl_ast::ExceptHandler],
        else_body: &[Stmt],
        finally_body: &[Stmt],
    ) {
        let before = self.facts.clone();
        let caught = self.caught.clone();
        for handler in handlers {
            self.expect_exception(handler.kind.as_ref());
        }
        self.check_block(body);
        self.caught = caught;
        let after_body = std::mem::replace(&mut self.facts, before);
        self.forget_assigned(body);
        let failed = std::mem::replace(&mut self.facts, after_body);
        self.check_block(else_body);
        let mut paths = Vec::new();
        if !terminates(body) && !terminates(else_body) {
            paths.push(std::mem::take(&mut self.facts));
        }
        for handler in handlers {
            self.facts.clone_from(&failed);
            if let Some(kind) = &handler.kind {
                self.infer(kind);
            }
            if let Some(alias) = &handler.alias {
                self.bind_dynamic(alias);
            }
            self.check_block(&handler.body);
            if !terminates(&handler.body) {
                paths.push(std::mem::take(&mut self.facts));
            }
        }
        // `finally` runs after any part, also after one that stopped in the middle.
        self.facts = failed;
        for handler in handlers {
            self.forget_assigned(&handler.body);
        }
        self.forget_assigned(else_body);
        self.check_block(finally_body);
        self.facts = merge(paths);
        self.forget_assigned(finally_body);
    }
}
