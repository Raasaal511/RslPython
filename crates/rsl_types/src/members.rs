//! Fields, methods, and arguments that a class does not have.
//!
//! A report stops the program from starting, so a name counts as known whenever some code that
//! the checker sees, or a base that it does not see, could provide it.

use std::collections::{HashMap, HashSet};

use rsl_ast::{Arg, ClassDef, Expr, ExprKind, ParamKind, Stmt, StmtKind};
use rsl_diagnostics::{ErrorCode, Span};

use crate::{
    Checker, EXCEPTIONS, FunctionSig, Type, TypeEnv, bound_names, builtin_methods, native,
    walk_statements,
};

/// Use of an attribute that was not known at that point.
pub struct Missing {
    ty: Type,
    name: String,
    span: Span,
}

/// Counts how often a body binds each name, without nested functions and classes.
pub fn bound_counts(body: &[Stmt]) -> HashMap<&str, usize> {
    let mut counts = HashMap::new();
    walk_statements(body, &mut |stmt| {
        bound_names(stmt, &mut |name| *counts.entry(name).or_default() += 1);
    });
    counts
}

/// Counts definitions of classes by name, also inside functions and classes.
pub fn count_classes<'a>(body: &'a [Stmt], counts: &mut HashMap<&'a str, usize>) {
    walk_statements(body, &mut |stmt| match &stmt.kind {
        StmtKind::Function(function) => count_classes(&function.body, counts),
        StmtKind::Class(class) => {
            *counts.entry(class.name.as_str()).or_default() += 1;
            count_classes(&class.body, counts);
        }
        _ => {}
    });
}

/// Value that the body of a class gives to a declared field.
pub fn field_value<'a>(class: &'a ClassDef, field: &str) -> Option<&'a Expr> {
    class.body.iter().find_map(|stmt| match &stmt.kind {
        StmtKind::Assign { name, value, .. } if name == field => Some(value),
        _ => None,
    })
}

/// Returns true for the argument `name=False`.
pub fn is_false(args: &[Arg], name: &str) -> bool {
    args.iter().any(|arg| {
        matches!(arg, Arg::Keyword(key, value)
            if key == name && matches!(value.kind, ExprKind::Bool(false)))
    })
}

/// Returns true when the constructor of a data class can leave the field out.
pub fn has_default(class: &ClassDef, field: &str) -> bool {
    match field_value(class, field).map(|value| &value.kind) {
        None => false,
        // Only `field(...)` without a default and without `**options` needs a value.
        Some(ExprKind::Call { callee, args }) if last_name(callee) == Some("field") => {
            args.iter().any(|arg| match arg {
                Arg::Keyword(key, _) => key == "default" || key == "default_factory",
                _ => true,
            })
        }
        Some(_) => true,
    }
}

/// `raises` for both `raises` and `testing.raises`.
fn last_name(expr: &Expr) -> Option<&str> {
    match &expr.kind {
        ExprKind::Name(name) | ExprKind::Attr { name, .. } => Some(name),
        _ => None,
    }
}

impl TypeEnv {
    /// Lists a class and its bases, or returns `None` when one of them is unknown.
    fn ancestors<'a>(&'a self, class: &'a str) -> Option<Vec<&'a str>> {
        let mut found = Vec::new();
        let mut pending = vec![class];
        while let Some(name) = pending.pop() {
            if found.contains(&name) {
                continue;
            }
            if let Some(sig) = self.classes.get(name) {
                if sig.opaque {
                    return None;
                }
                pending.extend(sig.bases.iter().rev().map(String::as_str));
            } else if matches!(name, "HttpError" | "PostgresError") {
                // The runtime gives them more fields.
                return None;
            } else if let Some((_, parent)) = EXCEPTIONS.iter().find(|(known, _)| *known == name) {
                pending.extend((!parent.is_empty()).then_some(*parent));
            } else if name != "object" {
                return None;
            }
            found.push(name);
        }
        Some(found)
    }

    /// Finds a plain method in a class or its bases, with the class that defines it.
    pub(crate) fn method(&self, class: &str, name: &str) -> Option<(String, FunctionSig)> {
        if self.ambiguous.contains(class) {
            return None;
        }
        let own = self.functions.get(&format!("{class}.{name}"));
        if let Some(sig) = own {
            return Some((class.to_string(), sig.clone()));
        }
        let ancestors = self.ancestors(class)?;
        let known = ancestors.iter().filter_map(|name| self.classes.get(*name));
        let several = known.clone().any(|sig| sig.bases.len() > 1);
        let mut owners = ancestors.iter().filter(|owner| {
            let key = format!("{owner}.{name}");
            let sig = self.classes.get(**owner);
            self.functions.contains_key(&key) || sig.is_some_and(|sig| sig.members.contains(name))
        });
        let owner = *owners.next()?;
        // With several bases the order of the lookup is not worked out here.
        if several && owners.next().is_some() {
            return None;
        }
        let sig = self.functions.get(&format!("{owner}.{name}"))?;
        Some((owner.to_string(), sig.clone()))
    }

    /// Returns false when no object of the class can have the attribute.
    fn may_have(&self, class: &str, name: &str) -> bool {
        if self.any_attrs {
            return true;
        }
        // A base class may rely on what its subclasses or their other bases define.
        let family = self.classes.keys().map(String::as_str);
        let mut family = family
            .filter(|known| self.inherits(known, class) == Some(true))
            .chain([class]);
        family.any(|member| {
            let Some(ancestors) = self.ancestors(member) else {
                return true;
            };
            ancestors.iter().any(|ancestor| {
                let Some(sig) = self.classes.get(*ancestor) else {
                    return (*ancestor == "BaseException" && matches!(name, "args" | "message"))
                        || (*ancestor == "SystemExit" && name == "code");
                };
                sig.members.contains(name)
                    || sig.members.contains("__getattr__")
                    || sig.fields.iter().any(|field| field.name == name)
            })
        })
    }
}

impl Checker {
    /// Records that objects of a type receive a field.
    pub(crate) fn add_member(&mut self, object: &Type, name: &str) {
        let env = &mut self.out.env;
        if let Type::Class(class) = object.without_none()
            && let Some(sig) = env.classes.get_mut(&class)
        {
            sig.members.insert(name.to_string());
            if sig.origin.is_file() {
                self.written.insert(name.to_string());
            }
        } else {
            env.loose_attrs.insert(name.to_string());
        }
    }

    /// Learns from `hasattr(x, "name")` and `setattr(x, "name", value)`.
    pub(crate) fn note_attr_call(&mut self, function: &str, args: &[Arg]) {
        let writes = function == "setattr";
        if !writes && function != "hasattr" {
            return;
        }
        if let Some(Arg::Positional(name)) = args.get(1)
            && let ExprKind::String(name) = &name.kind
        {
            self.out.env.loose_attrs.insert(name.clone());
        } else if writes {
            let object = args.first().map(|arg| self.out.expr_type(arg.expr().span));
            let env = &mut self.out.env;
            if let Some(Type::Class(class)) = object
                && let Some(sig) = env.classes.get_mut(&class)
            {
                sig.opaque = true;
            } else {
                env.any_attrs = true;
            }
        }
    }

    /// Notes a use of an attribute that has no declared type.
    pub(crate) fn check_attr(&mut self, ty: &Type, name: &str, span: Span) {
        let dunder = name.starts_with("__") && name.ends_with("__");
        if dunder || self.caught.contains("AttributeError") {
            return;
        }
        let native = matches!(ty, Type::Class(_) | Type::Bytes | Type::Moment(_));
        if native || builtin_methods(ty).is_some() {
            self.missing.push(Missing {
                ty: ty.clone(),
                name: name.to_string(),
                span,
            });
        }
    }

    /// Reports attributes that nothing in the module provides.
    pub(crate) fn report_missing(&mut self) {
        for Missing { ty, name, span } in std::mem::take(&mut self.missing) {
            let env = &self.out.env;
            let known = env.loose_attrs.contains(&name)
                || match &ty {
                    Type::Class(class) => {
                        env.may_have(class, &name) || env.assigned_elsewhere(&name)
                    }
                    Type::Bytes | Type::Moment(_) => {
                        let methods = native::methods(&ty).unwrap_or_default();
                        let fields = match ty {
                            Type::Moment(kind) => native::fields(kind),
                            _ => &[],
                        };
                        let mut known = methods.iter().chain(fields);
                        known.any(|(known, _)| *known == name)
                    }
                    ty => builtin_methods(ty).is_none_or(|known| known.contains(&name.as_str())),
                };
            if !known {
                self.error(
                    ErrorCode::UnknownAttribute,
                    format!("`{ty}` object has no attribute `{name}`"),
                    span,
                );
            }
        }
        let found = std::mem::take(&mut self.out.diagnostics);
        let mut found = found.into_diagnostics();
        found.sort_by_key(|diagnostic| diagnostic.span.start);
        for diagnostic in found {
            self.out.diagnostics.push(diagnostic);
        }
    }

    /// Remembers the class of the object that a name without annotation receives.
    pub(crate) fn remember_object(&mut self, name: &str, ty: &Type) {
        if !matches!(ty, Type::Class(_) | Type::Moment(_)) || self.shared.contains(name) {
            return;
        }
        self.remember(name, ty.clone());
        if self.scopes.len() == 1 && self.single.contains(name) {
            self.objects.insert(name.to_string(), ty.clone());
        }
    }

    /// Class of the object in a module-level name that never changes.
    pub(crate) fn object(&self, name: &str) -> Option<&Type> {
        let mut inner = self.scopes[1..].iter();
        let shadowed =
            inner.any(|scope| scope.names.contains_key(name) || scope.assigned.contains(name));
        if shadowed {
            return None;
        }
        self.objects.get(name)
    }

    /// The code inside `try` may probe for an attribute or a call that does not exist.
    pub(crate) fn expect_exception(&mut self, kind: Option<&Expr>) {
        match kind.map(|kind| &kind.kind) {
            Some(ExprKind::Name(name)) => {
                self.caught.insert(name.clone());
            }
            Some(ExprKind::Tuple(kinds)) => {
                for kind in kinds {
                    self.expect_exception(Some(kind));
                }
            }
            _ => {}
        }
    }

    /// `with raises(TypeError):` expects the error.
    pub(crate) fn expect_raises(&mut self, manager: &Expr) {
        if let ExprKind::Call { callee, args } = &manager.kind
            && last_name(callee) == Some("raises")
            && let Some(Arg::Positional(kind)) = args.first()
        {
            self.expect_exception(Some(kind));
        }
    }

    /// Reports missing, extra, and unknown arguments. `skip` parameters are given already.
    pub(crate) fn check_arg_count(
        &mut self,
        name: &str,
        args: &[Arg],
        sig: &FunctionSig,
        skip: usize,
        span: Span,
    ) {
        let unpacked = |arg: &Arg| matches!(arg, Arg::Star(_) | Arg::DoubleStar(_));
        if self.caught.contains("TypeError") || args.iter().any(unpacked) {
            return;
        }
        let has = |kind| sig.params.iter().any(|param| param.kind == kind);
        let params = sig.params.get(skip..).unwrap_or_default();
        let normal = params.iter().take_while(|it| it.kind == ParamKind::Normal);
        let normal: Vec<&str> = normal.map(|param| param.name.as_str()).collect();
        let positional = args.iter().filter(|it| matches!(it, Arg::Positional(_)));
        let positional = positional.count();
        if positional > normal.len() && !has(ParamKind::Star) {
            let takes = normal.len();
            let noun = if takes == 1 { "argument" } else { "arguments" };
            let message = format!("`{name}` takes {takes} positional {noun}, got {positional}");
            self.error(ErrorCode::ArgCount, message, span);
            return;
        }
        let mut given: HashSet<&str> = normal.into_iter().take(positional).collect();
        for arg in args {
            let Arg::Keyword(key, value) = arg else {
                continue;
            };
            let accepts = params.iter().any(|param| {
                param.name == *key
                    && matches!(param.kind, ParamKind::Normal | ParamKind::KeywordOnly)
            });
            if accepts && !given.insert(key) {
                let message = format!("`{name}` got argument `{key}` twice");
                self.error(ErrorCode::ArgCount, message, value.span);
            } else if !accepts && !has(ParamKind::DoubleStar) {
                let message = format!("`{name}` has no parameter `{key}`");
                self.error(ErrorCode::ArgCount, message, value.span);
            }
        }
        let missing = params
            .iter()
            .find(|param| param.required && !given.contains(param.name.as_str()));
        if let Some(param) = missing {
            let message = format!("`{name}` is missing argument `{}`", param.name);
            self.error(ErrorCode::ArgCount, message, span);
        }
    }
}
