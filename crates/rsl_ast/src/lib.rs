//! Spanned abstract syntax tree for `RslPython`.

use rsl_diagnostics::Span;

/// A complete source module.
#[derive(Clone, Debug, PartialEq)]
pub struct Module {
    /// Top-level statements.
    pub body: Vec<Stmt>,
    /// Span covering the module.
    pub span: Span,
}

/// Statement node.
#[derive(Clone, Debug, PartialEq)]
pub struct Stmt {
    /// Statement kind.
    pub kind: StmtKind,
    /// Source span.
    pub span: Span,
}

/// Statement variants.
#[derive(Clone, Debug, PartialEq)]
pub enum StmtKind {
    /// Expression used as a statement.
    Expr(Expr),
    /// Assignment or annotated binding.
    Assign {
        /// Target name.
        name: String,
        /// Optional strict type annotation.
        annotation: Option<TypeExpr>,
        /// Assigned value.
        value: Expr,
    },
    /// Function definition.
    Function(FunctionDef),
    /// Class definition.
    Class(ClassDef),
    /// `return` with optional value.
    Return(Option<Expr>),
    /// Conditional.
    If {
        /// Condition.
        condition: Expr,
        /// Then branch.
        then_body: Vec<Stmt>,
        /// Elif branches.
        elifs: Vec<(Expr, Vec<Stmt>)>,
        /// Else branch.
        else_body: Vec<Stmt>,
    },
    /// While loop.
    While {
        /// Condition.
        condition: Expr,
        /// Loop body.
        body: Vec<Stmt>,
    },
    /// For loop.
    For {
        /// Loop variable.
        name: String,
        /// Iterable expression.
        iter: Expr,
        /// Loop body.
        body: Vec<Stmt>,
    },
    /// Assignment to an attribute.
    AssignAttr {
        /// Target object.
        target: Expr,
        /// Attribute name.
        name: String,
        /// Assigned value.
        value: Expr,
    },
    /// Assignment to an index.
    AssignIndex {
        /// Target object.
        target: Expr,
        /// Index expression.
        index: Expr,
        /// Assigned value.
        value: Expr,
    },
    /// No-op.
    Pass,
    /// Break out of a loop.
    Break,
    /// Continue a loop.
    Continue,
    /// Constant binding.
    Const {
        /// Name.
        name: String,
        /// Optional type annotation.
        annotation: Option<TypeExpr>,
        /// Initial value.
        value: Expr,
    },
    /// `try` statement.
    Try {
        /// Protected body.
        body: Vec<Stmt>,
        /// Exception handlers.
        handlers: Vec<ExceptHandler>,
        /// Optional `finally` body.
        finally_body: Vec<Stmt>,
    },
    /// `raise` with an optional exception.
    Raise(Option<Expr>),
    /// `import` statement.
    Import {
        /// Module path.
        module: String,
        /// Optional alias.
        alias: Option<String>,
    },
    /// `from ... import ...` statement.
    ImportFrom {
        /// Module path.
        module: String,
        /// Imported names and optional aliases.
        names: Vec<(String, Option<String>)>,
    },
}

/// `except` handler.
#[derive(Clone, Debug, PartialEq)]
pub struct ExceptHandler {
    /// Exception type name, if specified.
    pub type_name: Option<String>,
    /// Optional bound name.
    pub alias: Option<String>,
    /// Handler body.
    pub body: Vec<Stmt>,
    /// Span.
    pub span: Span,
}

/// Class definition.
#[derive(Clone, Debug, PartialEq)]
pub struct ClassDef {
    /// Class name.
    pub name: String,
    /// Base class names.
    pub bases: Vec<String>,
    /// Class body.
    pub body: Vec<Stmt>,
    /// Span covering the definition.
    pub span: Span,
}

/// Function definition.
#[derive(Clone, Debug, PartialEq)]
pub struct FunctionDef {
    /// Function name.
    pub name: String,
    /// Parameters.
    pub params: Vec<Param>,
    /// Optional return annotation.
    pub return_type: Option<TypeExpr>,
    /// Function body.
    pub body: Vec<Stmt>,
    /// Span covering the definition.
    pub span: Span,
    /// `async def` function.
    pub is_async: bool,
}

/// Function parameter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Param {
    /// Parameter name.
    pub name: String,
    /// Optional strict type.
    pub annotation: Option<TypeExpr>,
    /// Span covering the parameter.
    pub span: Span,
}

/// Type annotation expression.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypeExpr {
    /// Type name.
    pub name: String,
    /// Span covering the annotation.
    pub span: Span,
}

/// Expression node.
#[derive(Clone, Debug, PartialEq)]
pub struct Expr {
    /// Expression kind.
    pub kind: ExprKind,
    /// Source span.
    pub span: Span,
}

/// Expression variants.
#[derive(Clone, Debug, PartialEq)]
pub enum ExprKind {
    /// Integer literal.
    Int(i64),
    /// Float literal.
    Float(f64),
    /// String literal.
    String(String),
    /// Boolean literal.
    Bool(bool),
    /// `None`.
    None,
    /// Name reference.
    Name(String),
    /// List literal.
    List(Vec<Expr>),
    /// Dict literal.
    Dict(Vec<(Expr, Expr)>),
    /// Unary operator.
    Unary {
        /// Operator.
        op: UnaryOp,
        /// Operand.
        expr: Box<Expr>,
    },
    /// Binary operator.
    Binary {
        /// Left operand.
        left: Box<Expr>,
        /// Operator.
        op: BinaryOp,
        /// Right operand.
        right: Box<Expr>,
    },
    /// Boolean `and` / `or`.
    Logical {
        /// Left operand.
        left: Box<Expr>,
        /// Operator.
        op: LogicalOp,
        /// Right operand.
        right: Box<Expr>,
    },
    /// Function call.
    Call {
        /// Callee.
        callee: Box<Expr>,
        /// Arguments.
        args: Vec<Expr>,
    },
    /// Index expression.
    Index {
        /// Target.
        target: Box<Expr>,
        /// Index.
        index: Box<Expr>,
    },
    /// Attribute access.
    Attr {
        /// Target.
        target: Box<Expr>,
        /// Attribute name.
        name: String,
    },
    /// `await` expression.
    Await(Box<Expr>),
}

/// Unary operators.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnaryOp {
    /// `+`
    Plus,
    /// `-`
    Minus,
    /// `not`
    Not,
}

/// Binary operators.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinaryOp {
    /// `+`
    Add,
    /// `-`
    Sub,
    /// `*`
    Mul,
    /// `/`
    Div,
    /// `//`
    FloorDiv,
    /// `%`
    Mod,
    /// `==`
    Eq,
    /// `!=`
    NotEq,
    /// `<`
    Lt,
    /// `<=`
    LtEq,
    /// `>`
    Gt,
    /// `>=`
    GtEq,
    /// `in`
    In,
}

/// Short-circuit logical operators.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogicalOp {
    /// `and`
    And,
    /// `or`
    Or,
}

impl Module {
    /// Pretty-prints the module for snapshot tests.
    #[must_use]
    pub fn dump(&self) -> String {
        let mut out = String::new();
        dump_stmts(&self.body, 0, &mut out);
        out
    }
}

fn dump_stmts(stmts: &[Stmt], indent: usize, out: &mut String) {
    for stmt in stmts {
        dump_stmt(stmt, indent, out);
    }
}

fn dump_stmt(stmt: &Stmt, indent: usize, out: &mut String) {
    let pad = "  ".repeat(indent);
    match &stmt.kind {
        StmtKind::Expr(expr) => {
            out.push_str(&pad);
            out.push_str("Expr ");
            dump_expr(expr, out);
            out.push('\n');
        }
        StmtKind::Assign {
            name,
            annotation,
            value,
        } => {
            out.push_str(&pad);
            out.push_str("Assign ");
            out.push_str(name);
            if let Some(annotation) = annotation {
                out.push_str(": ");
                out.push_str(&annotation.name);
            }
            out.push_str(" = ");
            dump_expr(value, out);
            out.push('\n');
        }
        StmtKind::Class(class) => {
            out.push_str(&pad);
            out.push_str("Class ");
            out.push_str(&class.name);
            if !class.bases.is_empty() {
                out.push('(');
                out.push_str(&class.bases.join(", "));
                out.push(')');
            }
            out.push('\n');
            dump_stmts(&class.body, indent + 1, out);
        }
        StmtKind::Function(function) => {
            out.push_str(&pad);
            out.push_str("Function ");
            out.push_str(&function.name);
            out.push('(');
            for (index, param) in function.params.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                out.push_str(&param.name);
                if let Some(annotation) = &param.annotation {
                    out.push_str(": ");
                    out.push_str(&annotation.name);
                }
            }
            out.push(')');
            if let Some(return_type) = &function.return_type {
                out.push_str(" -> ");
                out.push_str(&return_type.name);
            }
            out.push('\n');
            dump_stmts(&function.body, indent + 1, out);
        }
        StmtKind::Return(value) => {
            out.push_str(&pad);
            out.push_str("Return");
            if let Some(value) = value {
                out.push(' ');
                dump_expr(value, out);
            }
            out.push('\n');
        }
        StmtKind::If {
            condition,
            then_body,
            elifs,
            else_body,
        } => {
            out.push_str(&pad);
            out.push_str("If ");
            dump_expr(condition, out);
            out.push('\n');
            dump_stmts(then_body, indent + 1, out);
            for (elif_cond, elif_body) in elifs {
                out.push_str(&pad);
                out.push_str("Elif ");
                dump_expr(elif_cond, out);
                out.push('\n');
                dump_stmts(elif_body, indent + 1, out);
            }
            if !else_body.is_empty() {
                out.push_str(&pad);
                out.push_str("Else\n");
                dump_stmts(else_body, indent + 1, out);
            }
        }
        StmtKind::While { condition, body } => {
            out.push_str(&pad);
            out.push_str("While ");
            dump_expr(condition, out);
            out.push('\n');
            dump_stmts(body, indent + 1, out);
        }
        StmtKind::For { name, iter, body } => {
            out.push_str(&pad);
            out.push_str("For ");
            out.push_str(name);
            out.push_str(" in ");
            dump_expr(iter, out);
            out.push('\n');
            dump_stmts(body, indent + 1, out);
        }
        StmtKind::AssignAttr {
            target,
            name,
            value,
        } => {
            out.push_str(&pad);
            out.push_str("AssignAttr ");
            dump_expr(target, out);
            out.push('.');
            out.push_str(name);
            out.push_str(" = ");
            dump_expr(value, out);
            out.push('\n');
        }
        StmtKind::AssignIndex {
            target,
            index,
            value,
        } => {
            out.push_str(&pad);
            out.push_str("AssignIndex ");
            dump_expr(target, out);
            out.push('[');
            dump_expr(index, out);
            out.push_str("] = ");
            dump_expr(value, out);
            out.push('\n');
        }
        StmtKind::Pass => {
            out.push_str(&pad);
            out.push_str("Pass\n");
        }
        StmtKind::Break => {
            out.push_str(&pad);
            out.push_str("Break\n");
        }
        StmtKind::Continue => {
            out.push_str(&pad);
            out.push_str("Continue\n");
        }
        StmtKind::Const {
            name,
            annotation,
            value,
        } => {
            out.push_str(&pad);
            out.push_str("Const ");
            out.push_str(name);
            if let Some(annotation) = annotation {
                out.push_str(": ");
                out.push_str(&annotation.name);
            }
            out.push_str(" = ");
            dump_expr(value, out);
            out.push('\n');
        }
        StmtKind::Try {
            body,
            handlers,
            finally_body,
        } => {
            out.push_str(&pad);
            out.push_str("Try\n");
            dump_stmts(body, indent + 1, out);
            for handler in handlers {
                out.push_str(&pad);
                out.push_str("Except");
                if let Some(type_name) = &handler.type_name {
                    out.push(' ');
                    out.push_str(type_name);
                }
                out.push('\n');
                dump_stmts(&handler.body, indent + 1, out);
            }
            if !finally_body.is_empty() {
                out.push_str(&pad);
                out.push_str("Finally\n");
                dump_stmts(finally_body, indent + 1, out);
            }
        }
        StmtKind::Raise(value) => {
            out.push_str(&pad);
            out.push_str("Raise");
            if let Some(value) = value {
                out.push(' ');
                dump_expr(value, out);
            }
            out.push('\n');
        }
        StmtKind::Import { module, alias } => {
            out.push_str(&pad);
            out.push_str("Import ");
            out.push_str(module);
            if let Some(alias) = alias {
                out.push_str(" as ");
                out.push_str(alias);
            }
            out.push('\n');
        }
        StmtKind::ImportFrom { module, names } => {
            out.push_str(&pad);
            out.push_str("ImportFrom ");
            out.push_str(module);
            out.push_str(" import ");
            for (index, (name, alias)) in names.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                out.push_str(name);
                if let Some(alias) = alias {
                    out.push_str(" as ");
                    out.push_str(alias);
                }
            }
            out.push('\n');
        }
    }
}

fn dump_expr(expr: &Expr, out: &mut String) {
    match &expr.kind {
        ExprKind::Int(value) => out.push_str(&value.to_string()),
        ExprKind::Float(value) => out.push_str(&value.to_string()),
        ExprKind::String(value) => {
            out.push('"');
            out.push_str(value);
            out.push('"');
        }
        ExprKind::Bool(value) => out.push_str(if *value { "True" } else { "False" }),
        ExprKind::None => out.push_str("None"),
        ExprKind::Name(name) => out.push_str(name),
        ExprKind::Dict(pairs) => {
            out.push('{');
            for (index, (key, value)) in pairs.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                dump_expr(key, out);
                out.push_str(": ");
                dump_expr(value, out);
            }
            out.push('}');
        }
        ExprKind::List(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                dump_expr(item, out);
            }
            out.push(']');
        }
        ExprKind::Unary { op, expr } => {
            out.push('(');
            out.push_str(match op {
                UnaryOp::Plus => "+",
                UnaryOp::Minus => "-",
                UnaryOp::Not => "not ",
            });
            dump_expr(expr, out);
            out.push(')');
        }
        ExprKind::Binary { left, op, right } => {
            out.push('(');
            dump_expr(left, out);
            out.push(' ');
            out.push_str(match op {
                BinaryOp::Add => "+",
                BinaryOp::Sub => "-",
                BinaryOp::Mul => "*",
                BinaryOp::Div => "/",
                BinaryOp::FloorDiv => "//",
                BinaryOp::Mod => "%",
                BinaryOp::Eq => "==",
                BinaryOp::NotEq => "!=",
                BinaryOp::Lt => "<",
                BinaryOp::LtEq => "<=",
                BinaryOp::Gt => ">",
                BinaryOp::GtEq => ">=",
                BinaryOp::In => "in",
            });
            out.push(' ');
            dump_expr(right, out);
            out.push(')');
        }
        ExprKind::Logical { left, op, right } => {
            out.push('(');
            dump_expr(left, out);
            out.push(' ');
            out.push_str(match op {
                LogicalOp::And => "and",
                LogicalOp::Or => "or",
            });
            out.push(' ');
            dump_expr(right, out);
            out.push(')');
        }
        ExprKind::Call { callee, args } => {
            dump_expr(callee, out);
            out.push('(');
            for (index, arg) in args.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                dump_expr(arg, out);
            }
            out.push(')');
        }
        ExprKind::Index { target, index } => {
            dump_expr(target, out);
            out.push('[');
            dump_expr(index, out);
            out.push(']');
        }
        ExprKind::Attr { target, name } => {
            dump_expr(target, out);
            out.push('.');
            out.push_str(name);
        }
        ExprKind::Await(inner) => {
            out.push_str("await ");
            dump_expr(inner, out);
        }
    }
}
