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
        /// Body that runs when the loop ends without `break`.
        else_body: Vec<Stmt>,
    },
    /// For loop.
    For {
        /// Loop target: a name or a tuple of targets.
        target: Expr,
        /// Iterable expression.
        iter: Expr,
        /// Loop body.
        body: Vec<Stmt>,
        /// Body that runs when the loop ends without `break`.
        else_body: Vec<Stmt>,
    },
    /// Chained or unpacking assignment, such as `a, b = pair` or `a = b = 1`.
    Unpack {
        /// Targets, left to right.
        targets: Vec<Expr>,
        /// Assigned value.
        value: Expr,
    },
    /// Augmented assignment, such as `x += 1`.
    AugAssign {
        /// Target name, attribute, or index.
        target: Expr,
        /// Operator.
        op: BinaryOp,
        /// Right operand.
        value: Expr,
    },
    /// `del` of indexes or attributes.
    Delete(Vec<Expr>),
    /// `assert` with an optional message.
    Assert {
        /// Checked condition.
        condition: Expr,
        /// Optional message.
        message: Option<Expr>,
    },
    /// `global` declaration.
    Global(Vec<String>),
    /// `nonlocal` declaration.
    Nonlocal(Vec<String>),
    /// `with` statement.
    With {
        /// Context managers and optional targets.
        items: Vec<(Expr, Option<Expr>)>,
        /// Protected body.
        body: Vec<Stmt>,
        /// Whether it is `async with`.
        is_async: bool,
    },
    /// Annotation without a value, such as `x: int`.
    Declare {
        /// Variable or field.
        name: String,
        /// Strict type.
        annotation: TypeExpr,
    },
    /// Assignment to an attribute.
    AssignAttr {
        /// Target object.
        target: Expr,
        /// Attribute name.
        name: String,
        /// Type of the field, as in `self.x: int = 1`.
        annotation: Option<TypeExpr>,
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
        /// Body that runs when no exception was raised.
        else_body: Vec<Stmt>,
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
    /// Exception type expression, if specified.
    pub kind: Option<Expr>,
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
    /// Base class expressions.
    pub bases: Vec<Expr>,
    /// Class body.
    pub body: Vec<Stmt>,
    /// Decorators, outermost first.
    pub decorators: Vec<Expr>,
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
    /// Decorators, outermost first.
    pub decorators: Vec<Expr>,
}

/// How a parameter receives arguments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParamKind {
    /// Positional or keyword.
    Normal,
    /// Keyword only, declared after `*`.
    KeywordOnly,
    /// `*args`.
    Star,
    /// `**kwargs`.
    DoubleStar,
}

/// Function parameter.
#[derive(Clone, Debug, PartialEq)]
pub struct Param {
    /// Parameter name.
    pub name: String,
    /// Optional strict type.
    pub annotation: Option<TypeExpr>,
    /// Optional default value.
    pub default: Option<Expr>,
    /// How the parameter receives arguments.
    pub kind: ParamKind,
    /// Span covering the parameter.
    pub span: Span,
}

/// Type annotation expression.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypeExpr {
    /// Annotation kind.
    pub kind: TypeExprKind,
    /// Span covering the annotation.
    pub span: Span,
}

/// Type annotation kind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TypeExprKind {
    /// `int` or a class name.
    Name(String),
    /// `list[int]`.
    Generic {
        /// Name before the brackets.
        name: String,
        /// Types in the brackets.
        args: Vec<TypeExpr>,
    },
    /// `int | None`.
    Union(Vec<TypeExpr>),
    /// `...` in `tuple[int, ...]`.
    Ellipsis,
}

impl std::fmt::Display for TypeExpr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let joined = |types: &[Self], separator: &str| {
            let texts: Vec<String> = types.iter().map(ToString::to_string).collect();
            texts.join(separator)
        };
        match &self.kind {
            TypeExprKind::Name(name) => f.write_str(name),
            TypeExprKind::Generic { name, args } => write!(f, "{name}[{}]", joined(args, ", ")),
            TypeExprKind::Union(members) => f.write_str(&joined(members, " | ")),
            TypeExprKind::Ellipsis => f.write_str("..."),
        }
    }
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
    /// Integer literal that does not fit 64 bits, as decimal text.
    BigInt(String),
    /// Float literal.
    Float(f64),
    /// String literal.
    String(String),
    /// Bytes literal.
    Bytes(Vec<u8>),
    /// Boolean literal.
    Bool(bool),
    /// `None`.
    None,
    /// Name reference.
    Name(String),
    /// List literal.
    List(Vec<Expr>),
    /// Dict literal. An entry `**mapping` has the key `DictSpread` and the mapping as value.
    Dict(Vec<(Expr, Expr)>),
    /// Key of the entry `**mapping` of a dict literal.
    DictSpread,
    /// `*value` in a list, tuple, or set display, or a target that collects the rest.
    Starred(Box<Expr>),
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
        args: Vec<Arg>,
    },
    /// Tuple literal.
    Tuple(Vec<Expr>),
    /// Set literal.
    Set(Vec<Expr>),
    /// Slice used as an index.
    Slice {
        /// Start.
        lower: Option<Box<Expr>>,
        /// Stop.
        upper: Option<Box<Expr>>,
        /// Step.
        step: Option<Box<Expr>>,
    },
    /// `lambda` expression.
    Lambda {
        /// Parameters.
        params: Vec<Param>,
        /// Result expression.
        body: Box<Expr>,
    },
    /// `then if condition else otherwise`.
    IfElse {
        /// Condition.
        condition: Box<Expr>,
        /// Value when true.
        then: Box<Expr>,
        /// Value when false.
        otherwise: Box<Expr>,
    },
    /// Comprehension.
    Comprehension {
        /// Produced container.
        kind: ComprehensionKind,
        /// Element, or key for a dict.
        element: Box<Expr>,
        /// Value for a dict.
        value: Option<Box<Expr>>,
        /// `for` clauses.
        clauses: Vec<Clause>,
    },
    /// Chained comparison, such as `1 < x < 3`.
    Chain {
        /// First operand.
        first: Box<Expr>,
        /// Following operators and operands.
        rest: Vec<(BinaryOp, Expr)>,
    },
    /// f-string.
    Format(Vec<FormatPart>),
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

/// Call argument.
#[derive(Clone, Debug, PartialEq)]
pub enum Arg {
    /// Positional.
    Positional(Expr),
    /// `name=value`.
    Keyword(String, Expr),
    /// `*values`.
    Star(Expr),
    /// `**mapping`.
    DoubleStar(Expr),
}

impl Arg {
    /// Returns the argument expression.
    #[must_use]
    pub const fn expr(&self) -> &Expr {
        match self {
            Self::Positional(expr)
            | Self::Keyword(_, expr)
            | Self::Star(expr)
            | Self::DoubleStar(expr) => expr,
        }
    }
}

/// Container built by a comprehension.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ComprehensionKind {
    /// `[...]`, and also `(...)` because generators are evaluated eagerly.
    List,
    /// `{...}`
    Set,
    /// `{k: v ...}`
    Dict,
}

/// One `for` clause of a comprehension.
#[derive(Clone, Debug, PartialEq)]
pub struct Clause {
    /// Loop target.
    pub target: Expr,
    /// Iterable.
    pub iter: Expr,
    /// `if` filters.
    pub filters: Vec<Expr>,
}

/// Piece of an f-string.
#[derive(Clone, Debug, PartialEq)]
pub enum FormatPart {
    /// Literal text.
    Text(String),
    /// Interpolated value.
    Value {
        /// Expression.
        expr: Expr,
        /// `!r` was used.
        repr: bool,
        /// Format specification after `:`.
        spec: String,
    },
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
    /// `~`
    Invert,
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
    /// `not in`
    NotIn,
    /// `is`
    Is,
    /// `is not`
    IsNot,
    /// `**`
    Pow,
    /// `&`
    BitAnd,
    /// `|`
    BitOr,
    /// `^`
    BitXor,
    /// `<<`
    Shl,
    /// `>>`
    Shr,
}

impl BinaryOp {
    /// Source text of the operator.
    #[must_use]
    pub const fn symbol(self) -> &'static str {
        match self {
            Self::Add => "+",
            Self::Sub => "-",
            Self::Mul => "*",
            Self::Div => "/",
            Self::FloorDiv => "//",
            Self::Mod => "%",
            Self::Eq => "==",
            Self::NotEq => "!=",
            Self::Lt => "<",
            Self::LtEq => "<=",
            Self::Gt => ">",
            Self::GtEq => ">=",
            Self::In => "in",
            Self::NotIn => "not in",
            Self::Is => "is",
            Self::IsNot => "is not",
            Self::Pow => "**",
            Self::BitAnd => "&",
            Self::BitOr => "|",
            Self::BitXor => "^",
            Self::Shl => "<<",
            Self::Shr => ">>",
        }
    }

    /// Returns true for operators that produce a bool.
    #[must_use]
    pub const fn is_comparison(self) -> bool {
        matches!(
            self,
            Self::Eq
                | Self::NotEq
                | Self::Lt
                | Self::LtEq
                | Self::Gt
                | Self::GtEq
                | Self::In
                | Self::NotIn
                | Self::Is
                | Self::IsNot
        )
    }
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

fn line(out: &mut String, indent: usize, text: &str) {
    out.push_str(&"  ".repeat(indent));
    out.push_str(text);
    out.push('\n');
}

fn typed_name(name: &str, annotation: Option<&TypeExpr>) -> String {
    annotation.map_or_else(
        || name.to_string(),
        |annotation| format!("{name}: {annotation}"),
    )
}

fn params_text(params: &[Param]) -> String {
    let texts: Vec<String> = params
        .iter()
        .map(|param| {
            let prefix = match param.kind {
                ParamKind::Star => "*",
                ParamKind::DoubleStar => "**",
                ParamKind::Normal | ParamKind::KeywordOnly => "",
            };
            let mut text = format!(
                "{prefix}{}",
                typed_name(&param.name, param.annotation.as_ref())
            );
            if let Some(default) = &param.default {
                text.push_str(" = ");
                text.push_str(&expr_text(default));
            }
            text
        })
        .collect();
    texts.join(", ")
}

fn dump_stmt(stmt: &Stmt, indent: usize, out: &mut String) {
    let text = match &stmt.kind {
        StmtKind::Expr(expr) => format!("Expr {}", expr_text(expr)),
        StmtKind::Assign {
            name,
            annotation,
            value,
        } => format!(
            "Assign {} = {}",
            typed_name(name, annotation.as_ref()),
            expr_text(value)
        ),
        StmtKind::Const {
            name,
            annotation,
            value,
        } => format!(
            "Const {} = {}",
            typed_name(name, annotation.as_ref()),
            expr_text(value)
        ),
        StmtKind::Unpack { targets, value } => {
            let mut text = "Unpack".to_string();
            for target in targets {
                text.push(' ');
                text.push_str(&expr_text(target));
                text.push_str(" =");
            }
            format!("{text} {}", expr_text(value))
        }
        StmtKind::AugAssign { target, op, value } => format!(
            "AugAssign {} {}= {}",
            expr_text(target),
            op.symbol(),
            expr_text(value)
        ),
        StmtKind::Delete(targets) => format!("Delete {}", list_text(targets)),
        StmtKind::Assert { condition, .. } => format!("Assert {}", expr_text(condition)),
        StmtKind::Global(names) => format!("Global {}", names.join(", ")),
        StmtKind::Nonlocal(names) => format!("Nonlocal {}", names.join(", ")),
        StmtKind::Declare { name, annotation } => format!("Declare {name}: {annotation}"),
        StmtKind::AssignAttr {
            target,
            name,
            annotation,
            value,
        } => format!(
            "AssignAttr {}.{} = {}",
            expr_text(target),
            typed_name(name, annotation.as_ref()),
            expr_text(value)
        ),
        StmtKind::AssignIndex {
            target,
            index,
            value,
        } => format!(
            "AssignIndex {}[{}] = {}",
            expr_text(target),
            expr_text(index),
            expr_text(value)
        ),
        StmtKind::Return(value) => optional("Return", value.as_ref()),
        StmtKind::Raise(value) => optional("Raise", value.as_ref()),
        StmtKind::Pass => "Pass".to_string(),
        StmtKind::Break => "Break".to_string(),
        StmtKind::Continue => "Continue".to_string(),
        StmtKind::Import { module, alias } => {
            format!("Import {}", aliased(module, alias.as_deref()))
        }
        StmtKind::ImportFrom { module, names } => {
            let names: Vec<String> = names
                .iter()
                .map(|(name, alias)| aliased(name, alias.as_deref()))
                .collect();
            format!("ImportFrom {module} import {}", names.join(", "))
        }
        StmtKind::Class(class) => {
            let bases = if class.bases.is_empty() {
                String::new()
            } else {
                format!("({})", list_text(&class.bases))
            };
            line(out, indent, &format!("Class {}{bases}", class.name));
            return dump_stmts(&class.body, indent + 1, out);
        }
        StmtKind::Function(function) => {
            let returns = function
                .return_type
                .as_ref()
                .map_or_else(String::new, |ty| format!(" -> {ty}"));
            line(
                out,
                indent,
                &format!(
                    "Function {}({}){returns}",
                    function.name,
                    params_text(&function.params)
                ),
            );
            return dump_stmts(&function.body, indent + 1, out);
        }
        StmtKind::If {
            condition,
            then_body,
            elifs,
            else_body,
        } => {
            line(out, indent, &format!("If {}", expr_text(condition)));
            dump_stmts(then_body, indent + 1, out);
            for (condition, body) in elifs {
                line(out, indent, &format!("Elif {}", expr_text(condition)));
                dump_stmts(body, indent + 1, out);
            }
            return dump_section("Else", else_body, indent, out);
        }
        StmtKind::While {
            condition,
            body,
            else_body,
        } => {
            line(out, indent, &format!("While {}", expr_text(condition)));
            dump_stmts(body, indent + 1, out);
            return dump_section("Else", else_body, indent, out);
        }
        StmtKind::For {
            target,
            iter,
            body,
            else_body,
        } => {
            line(
                out,
                indent,
                &format!("For {} in {}", expr_text(target), expr_text(iter)),
            );
            dump_stmts(body, indent + 1, out);
            return dump_section("Else", else_body, indent, out);
        }
        StmtKind::With {
            items,
            body,
            is_async,
        } => {
            let managers: Vec<String> = items.iter().map(|(expr, _)| expr_text(expr)).collect();
            let word = if *is_async { "AsyncWith" } else { "With" };
            line(out, indent, &format!("{word} {}", managers.join(", ")));
            return dump_stmts(body, indent + 1, out);
        }
        StmtKind::Try {
            body,
            handlers,
            else_body,
            finally_body,
        } => {
            line(out, indent, "Try");
            dump_stmts(body, indent + 1, out);
            for handler in handlers {
                line(out, indent, &optional("Except", handler.kind.as_ref()));
                dump_stmts(&handler.body, indent + 1, out);
            }
            dump_section("Else", else_body, indent, out);
            return dump_section("Finally", finally_body, indent, out);
        }
    };
    line(out, indent, &text);
}

fn dump_section(title: &str, body: &[Stmt], indent: usize, out: &mut String) {
    if !body.is_empty() {
        line(out, indent, title);
        dump_stmts(body, indent + 1, out);
    }
}

fn optional(title: &str, value: Option<&Expr>) -> String {
    value.map_or_else(
        || title.to_string(),
        |value| format!("{title} {}", expr_text(value)),
    )
}

fn aliased(name: &str, alias: Option<&str>) -> String {
    alias.map_or_else(|| name.to_string(), |alias| format!("{name} as {alias}"))
}

fn list_text(items: &[Expr]) -> String {
    items.iter().map(expr_text).collect::<Vec<_>>().join(", ")
}

fn slice_bound(bound: Option<&Expr>) -> String {
    bound.map_or_else(String::new, expr_text)
}

fn expr_text(expr: &Expr) -> String {
    match &expr.kind {
        ExprKind::Int(value) => value.to_string(),
        ExprKind::BigInt(value) => value.clone(),
        ExprKind::Float(value) => value.to_string(),
        ExprKind::String(value) => format!("\"{value}\""),
        ExprKind::Bytes(value) => format!("b\"{}\"", value.escape_ascii()),
        ExprKind::Bool(value) => if *value { "True" } else { "False" }.to_string(),
        ExprKind::None => "None".to_string(),
        ExprKind::Name(name) => name.clone(),
        ExprKind::Dict(pairs) => {
            let pairs: Vec<String> = pairs
                .iter()
                .map(|(key, value)| match key.kind {
                    ExprKind::DictSpread => format!("**{}", expr_text(value)),
                    _ => format!("{}: {}", expr_text(key), expr_text(value)),
                })
                .collect();
            format!("{{{}}}", pairs.join(", "))
        }
        ExprKind::List(items) => format!("[{}]", list_text(items)),
        ExprKind::Set(items) => format!("{{{}}}", list_text(items)),
        ExprKind::Tuple(items) => format!("({},)", list_text(items)),
        ExprKind::Slice { lower, upper, step } => format!(
            "{}:{}:{}",
            slice_bound(lower.as_deref()),
            slice_bound(upper.as_deref()),
            slice_bound(step.as_deref())
        ),
        ExprKind::Lambda { params, body } => {
            format!("(lambda {}: {})", params_text(params), expr_text(body))
        }
        ExprKind::IfElse {
            condition,
            then,
            otherwise,
        } => format!(
            "({} if {} else {})",
            expr_text(then),
            expr_text(condition),
            expr_text(otherwise)
        ),
        ExprKind::Comprehension {
            element,
            value,
            clauses,
            ..
        } => {
            let mut text = expr_text(element);
            if let Some(value) = value {
                text = format!("{text}: {}", expr_text(value));
            }
            for clause in clauses {
                text = format!(
                    "{text} for {} in {}",
                    expr_text(&clause.target),
                    expr_text(&clause.iter)
                );
                for filter in &clause.filters {
                    text = format!("{text} if {}", expr_text(filter));
                }
            }
            format!("[{text}]")
        }
        ExprKind::Chain { first, rest } => {
            let mut text = expr_text(first);
            for (op, operand) in rest {
                text = format!("{text} {} {}", op.symbol(), expr_text(operand));
            }
            format!("({text})")
        }
        ExprKind::Format(parts) => {
            let parts: Vec<String> = parts
                .iter()
                .map(|part| match part {
                    FormatPart::Text(text) => text.clone(),
                    FormatPart::Value { expr, .. } => format!("{{{}}}", expr_text(expr)),
                })
                .collect();
            format!("f\"{}\"", parts.concat())
        }
        ExprKind::Unary { op, expr } => {
            let symbol = match op {
                UnaryOp::Plus => "+",
                UnaryOp::Minus => "-",
                UnaryOp::Not => "not ",
                UnaryOp::Invert => "~",
            };
            format!("({symbol}{})", expr_text(expr))
        }
        ExprKind::Binary { left, op, right } => {
            format!("({} {} {})", expr_text(left), op.symbol(), expr_text(right))
        }
        ExprKind::Logical { left, op, right } => {
            let symbol = match op {
                LogicalOp::And => "and",
                LogicalOp::Or => "or",
            };
            format!("({} {symbol} {})", expr_text(left), expr_text(right))
        }
        ExprKind::Call { callee, args } => {
            let args: Vec<String> = args
                .iter()
                .map(|arg| match arg {
                    Arg::Positional(expr) => expr_text(expr),
                    Arg::Keyword(name, expr) => format!("{name}={}", expr_text(expr)),
                    Arg::Star(expr) => format!("*{}", expr_text(expr)),
                    Arg::DoubleStar(expr) => format!("**{}", expr_text(expr)),
                })
                .collect();
            format!("{}({})", expr_text(callee), args.join(", "))
        }
        ExprKind::Index { target, index } => {
            format!("{}[{}]", expr_text(target), expr_text(index))
        }
        ExprKind::Attr { target, name } => format!("{}.{name}", expr_text(target)),
        ExprKind::Await(inner) => format!("await {}", expr_text(inner)),
        ExprKind::Starred(inner) => format!("*{}", expr_text(inner)),
        ExprKind::DictSpread => "**".to_string(),
    }
}
