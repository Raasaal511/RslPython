//! Recursive-descent parser with precedence-climbing expressions.

use rsl_ast::{
    Arg, BinaryOp, ClassDef, Clause, ComprehensionKind, ExceptHandler, Expr, ExprKind, FormatPart,
    FunctionDef, LogicalOp, Module, Param, ParamKind, Stmt, StmtKind, TypeExpr, TypeExprKind,
    UnaryOp,
};
use rsl_diagnostics::{Diagnostic, DiagnosticBag, ErrorCode, Span};
use rsl_lexer::{FormatToken, Token, TokenKind, lex, lex_expression};

/// Deepest accepted nesting of expressions and blocks.
const MAX_DEPTH: usize = 200;

/// Parser output.
#[derive(Clone, Debug)]
pub struct ParseOutput {
    /// Parsed module, even if some diagnostics were produced.
    pub module: Module,
    /// Parse diagnostics.
    pub diagnostics: DiagnosticBag,
}

/// Parses source text into a module.
#[must_use]
pub fn parse(source: &str) -> ParseOutput {
    let lexed = lex(source);
    let mut parser = Parser::new(lexed.tokens);
    parser.diagnostics = lexed.diagnostics;
    let module = parser.parse_module();
    ParseOutput {
        module,
        diagnostics: parser.diagnostics,
    }
}

struct Parser {
    tokens: Vec<Token>,
    index: usize,
    diagnostics: DiagnosticBag,
    eof: Token,
    depth: usize,
    /// The last statement ended with `;`.
    semicolon: bool,
}

impl Parser {
    fn new(tokens: Vec<Token>) -> Self {
        let eof = tokens.last().cloned().unwrap_or(Token {
            kind: TokenKind::Eof,
            span: Span::point(0),
        });
        Self {
            tokens,
            index: 0,
            diagnostics: DiagnosticBag::new(),
            eof,
            depth: 0,
            semicolon: false,
        }
    }

    fn parse_module(&mut self) -> Module {
        let start = self.current_span();
        let mut body = Vec::new();
        self.skip_newlines();
        while !self.at_eof() {
            if self.check(&TokenKind::Dedent) || self.check(&TokenKind::Indent) {
                self.diagnostics.push(Diagnostic::error(
                    ErrorCode::UnexpectedToken,
                    format!("unexpected {}", self.current().kind.describe()),
                    self.current_span(),
                ));
                self.advance();
                continue;
            }
            if self.parse_stmt_into(&mut body).is_none() {
                self.synchronize();
            }
            self.skip_newlines();
        }
        Module {
            body,
            span: start.merge(self.current_span()),
        }
    }

    /// Parses one statement into `body`. An `import` line may give several statements.
    fn parse_stmt_into(&mut self, body: &mut Vec<Stmt>) -> Option<()> {
        if self.check(&TokenKind::Import) {
            return self.parse_import(body);
        }
        body.push(self.parse_stmt()?);
        Some(())
    }

    fn parse_stmt(&mut self) -> Option<Stmt> {
        match &self.current().kind {
            TokenKind::Class => self.parse_class(),
            TokenKind::Def => self.parse_function(false),
            TokenKind::Async => self.parse_async(),
            TokenKind::Break => self.parse_break(),
            TokenKind::Continue => self.parse_continue(),
            TokenKind::If => self.parse_if(),
            TokenKind::While => self.parse_while(),
            TokenKind::For => self.parse_for(),
            TokenKind::Return => self.parse_return(),
            TokenKind::Pass => self.parse_pass(),
            TokenKind::Const => self.parse_const(),
            TokenKind::Try => self.parse_try(),
            TokenKind::Raise => self.parse_raise(),
            TokenKind::From => self.parse_import_from(),
            TokenKind::At => self.parse_decorated(),
            TokenKind::With => self.parse_with(false),
            TokenKind::Del => self.parse_del(),
            TokenKind::Assert => self.parse_assert(),
            TokenKind::Global => self.parse_scope_names(true),
            TokenKind::Nonlocal => self.parse_scope_names(false),
            _ => self.parse_simple_stmt(),
        }
    }

    fn parse_class(&mut self) -> Option<Stmt> {
        let start = self.expect(TokenKind::Class, "`class`")?;
        let (name, name_span) = self.expect_ident("class name")?;
        let mut bases = Vec::new();
        if self.eat(&TokenKind::LParen) {
            bases = self.comma_list(&TokenKind::RParen, Self::parse_expr)?;
            self.expect(TokenKind::RParen, "`)`")?;
        }
        let body = self.parse_suite()?;
        let span = start.merge(body.last().map_or(name_span, |stmt| stmt.span));
        Some(Stmt {
            kind: StmtKind::Class(ClassDef {
                name,
                bases,
                body,
                decorators: Vec::new(),
                span,
            }),
            span,
        })
    }

    fn parse_decorated(&mut self) -> Option<Stmt> {
        let mut decorators = Vec::new();
        while self.eat(&TokenKind::At) {
            decorators.push(self.parse_expr()?);
            self.finish_stmt();
            self.skip_newlines();
        }
        if self.check(&TokenKind::Import) {
            self.error(
                ErrorCode::ExpectedToken,
                "expected `def` or `class` after a decorator",
                self.current_span(),
            );
            return None;
        }
        let mut stmt = self.parse_stmt()?;
        match &mut stmt.kind {
            StmtKind::Function(function) => function.decorators = decorators,
            StmtKind::Class(class) => class.decorators = decorators,
            _ => {
                self.error(
                    ErrorCode::ExpectedToken,
                    "expected `def` or `class` after a decorator",
                    stmt.span,
                );
                return None;
            }
        }
        Some(stmt)
    }

    fn parse_with(&mut self, is_async: bool) -> Option<Stmt> {
        let start = self.expect(TokenKind::With, "`with`")?;
        let mut items = Vec::new();
        loop {
            let manager = self.parse_expr()?;
            let target = if self.eat(&TokenKind::As) {
                let target = self.parse_postfix()?;
                self.check_target(&target)?;
                Some(target)
            } else {
                None
            };
            items.push((manager, target));
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        let body = self.parse_suite()?;
        Some(Stmt {
            kind: StmtKind::With {
                items,
                body,
                is_async,
            },
            span: start,
        })
    }

    fn parse_del(&mut self) -> Option<Stmt> {
        let start = self.expect(TokenKind::Del, "`del`")?;
        let mut targets = Vec::new();
        loop {
            let target = self.parse_postfix()?;
            if !matches!(target.kind, ExprKind::Index { .. } | ExprKind::Attr { .. }) {
                self.error(
                    ErrorCode::InvalidAssignTarget,
                    "`del` supports indexes and attributes only",
                    target.span,
                );
                return None;
            }
            targets.push(target);
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.finish_stmt();
        Some(Stmt {
            kind: StmtKind::Delete(targets),
            span: start,
        })
    }

    fn parse_assert(&mut self) -> Option<Stmt> {
        let start = self.expect(TokenKind::Assert, "`assert`")?;
        let condition = self.parse_expr()?;
        let message = if self.eat(&TokenKind::Comma) {
            Some(self.parse_expr()?)
        } else {
            None
        };
        self.finish_stmt();
        Some(Stmt {
            span: start.merge(condition.span),
            kind: StmtKind::Assert { condition, message },
        })
    }

    fn parse_scope_names(&mut self, global: bool) -> Option<Stmt> {
        let start = self.advance().span;
        let mut names = Vec::new();
        loop {
            names.push(self.expect_ident("name")?.0);
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.finish_stmt();
        Some(Stmt {
            kind: if global {
                StmtKind::Global(names)
            } else {
                StmtKind::Nonlocal(names)
            },
            span: start,
        })
    }

    fn parse_const(&mut self) -> Option<Stmt> {
        let start = self.expect(TokenKind::Const, "`const`")?;
        let (name, _) = self.expect_ident("constant name")?;
        let annotation = if self.check(&TokenKind::Colon) {
            self.advance();
            Some(self.parse_type()?)
        } else {
            None
        };
        self.expect(TokenKind::Eq, "`=`")?;
        let value = self.parse_expr()?;
        self.finish_stmt();
        Some(Stmt {
            span: start.merge(value.span),
            kind: StmtKind::Const {
                name,
                annotation,
                value,
            },
        })
    }

    fn parse_try(&mut self) -> Option<Stmt> {
        let start = self.expect(TokenKind::Try, "`try`")?;
        let body = self.parse_suite()?;
        let mut handlers = Vec::new();
        while self.check(&TokenKind::Except) {
            let except_start = self.advance().span;
            let kind = if self.check(&TokenKind::Colon) {
                None
            } else {
                Some(self.parse_expr()?)
            };
            let alias = if kind.is_some() && self.eat(&TokenKind::As) {
                Some(self.expect_ident("exception name")?.0)
            } else {
                None
            };
            let handler_body = self.parse_suite()?;
            let span =
                except_start.merge(handler_body.last().map_or(except_start, |stmt| stmt.span));
            handlers.push(ExceptHandler {
                kind,
                alias,
                body: handler_body,
                span,
            });
        }
        let else_body = if !handlers.is_empty() && self.eat(&TokenKind::Else) {
            self.parse_suite()?
        } else {
            Vec::new()
        };
        let finally_body = if self.eat(&TokenKind::Finally) {
            self.parse_suite()?
        } else {
            Vec::new()
        };
        if handlers.is_empty() && finally_body.is_empty() {
            self.error(
                ErrorCode::ExpectedToken,
                "expected `except` or `finally`",
                start,
            );
        }
        Some(Stmt {
            kind: StmtKind::Try {
                body,
                handlers,
                else_body,
                finally_body,
            },
            span: start,
        })
    }

    fn parse_raise(&mut self) -> Option<Stmt> {
        let start = self.expect(TokenKind::Raise, "`raise`")?;
        let value = if self.at_stmt_end() {
            None
        } else {
            Some(self.parse_expr()?)
        };
        self.finish_stmt();
        let span = value.as_ref().map_or(start, |expr| start.merge(expr.span));
        Some(Stmt {
            kind: StmtKind::Raise(value),
            span,
        })
    }

    /// Parses `import a, b as c`. Each name becomes its own statement.
    fn parse_import(&mut self, body: &mut Vec<Stmt>) -> Option<()> {
        self.expect(TokenKind::Import, "`import`")?;
        loop {
            let start = self.current_span();
            let module = self.parse_module_path()?;
            let alias = if self.check(&TokenKind::As) {
                self.advance();
                Some(self.expect_ident("import alias")?.0)
            } else {
                None
            };
            let span = self.span_from(start);
            body.push(Stmt {
                kind: StmtKind::Import { module, alias },
                span,
            });
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.finish_stmt();
        Some(())
    }

    fn parse_import_from(&mut self) -> Option<Stmt> {
        let start = self.expect(TokenKind::From, "`from`")?;
        // Leading dots mean the package of this module and the ones around it.
        let mut module = String::new();
        while self.eat(&TokenKind::Dot) {
            module.push('.');
        }
        if module.is_empty() || !self.check(&TokenKind::Import) {
            module.push_str(&self.parse_module_path()?);
        }
        self.expect(TokenKind::Import, "`import`")?;
        let mut names = Vec::new();
        let parens = self.eat(&TokenKind::LParen);
        loop {
            if parens && self.check(&TokenKind::RParen) && !names.is_empty() {
                break;
            }
            let (name, _) = self.expect_ident("imported name")?;
            let alias = if self.check(&TokenKind::As) {
                self.advance();
                Some(self.expect_ident("import alias")?.0)
            } else {
                None
            };
            names.push((name, alias));
            if self.check(&TokenKind::Comma) {
                self.advance();
                continue;
            }
            break;
        }
        if parens {
            self.expect(TokenKind::RParen, "`)`")?;
        }
        self.finish_stmt();
        Some(Stmt {
            kind: StmtKind::ImportFrom { module, names },
            span: start,
        })
    }

    fn parse_module_path(&mut self) -> Option<String> {
        let (mut path, _) = self.expect_ident("module name")?;
        while self.check(&TokenKind::Dot) {
            self.advance();
            let (part, _) = self.expect_ident("module name")?;
            path.push('.');
            path.push_str(&part);
        }
        Some(path)
    }

    fn parse_break(&mut self) -> Option<Stmt> {
        let span = self.expect(TokenKind::Break, "`break`")?;
        self.finish_stmt();
        Some(Stmt {
            kind: StmtKind::Break,
            span,
        })
    }

    fn parse_continue(&mut self) -> Option<Stmt> {
        let span = self.expect(TokenKind::Continue, "`continue`")?;
        self.finish_stmt();
        Some(Stmt {
            kind: StmtKind::Continue,
            span,
        })
    }

    fn parse_async(&mut self) -> Option<Stmt> {
        let start = self.expect(TokenKind::Async, "`async`")?;
        let mut stmt = if self.check(&TokenKind::With) {
            self.parse_with(true)?
        } else {
            self.parse_function(true)?
        };
        stmt.span = start.merge(stmt.span);
        Some(stmt)
    }

    fn parse_function(&mut self, is_async: bool) -> Option<Stmt> {
        let start = self.expect(TokenKind::Def, "`def`")?;
        let (name, name_span) = self.expect_ident("function name")?;
        self.expect(TokenKind::LParen, "`(`")?;
        let params = self.parse_params(&TokenKind::RParen, true)?;
        self.expect(TokenKind::RParen, "`)`")?;
        let return_type = if self.eat(&TokenKind::Arrow) {
            Some(self.parse_type()?)
        } else {
            None
        };
        let body = self.parse_suite()?;
        let span = start.merge(body.last().map_or(name_span, |stmt| stmt.span));
        Some(Stmt {
            kind: StmtKind::Function(FunctionDef {
                name,
                params,
                return_type,
                body,
                span,
                is_async,
                decorators: Vec::new(),
            }),
            span,
        })
    }

    fn parse_params(&mut self, end: &TokenKind, typed: bool) -> Option<Vec<Param>> {
        let mut params: Vec<Param> = Vec::new();
        let mut keyword_only = false;
        while !self.check(end) {
            let kind = if self.eat(&TokenKind::StarStar) {
                ParamKind::DoubleStar
            } else if self.eat(&TokenKind::Star) {
                if self.eat(&TokenKind::Comma) {
                    keyword_only = true;
                    continue;
                }
                ParamKind::Star
            } else if keyword_only {
                ParamKind::KeywordOnly
            } else {
                ParamKind::Normal
            };
            let param = self.parse_param(kind, typed)?;
            let duplicate = params.iter().any(|other| other.name == param.name);
            let after_rest = params
                .last()
                .is_some_and(|last| last.kind == ParamKind::DoubleStar);
            let missing_default = kind == ParamKind::Normal
                && param.default.is_none()
                && params.iter().any(|other| other.default.is_some());
            if duplicate || after_rest || missing_default {
                self.error(
                    ErrorCode::UnexpectedToken,
                    if duplicate {
                        format!("duplicate parameter `{}`", param.name)
                    } else if after_rest {
                        "parameters cannot follow `**`".to_string()
                    } else {
                        "parameter without a default follows one with a default".to_string()
                    },
                    param.span,
                );
                return None;
            }
            keyword_only |= kind == ParamKind::Star;
            params.push(param);
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        Some(params)
    }

    fn parse_param(&mut self, kind: ParamKind, typed: bool) -> Option<Param> {
        let (name, span) = self.expect_ident("parameter name")?;
        let annotation = if typed && self.eat(&TokenKind::Colon) {
            Some(self.parse_type()?)
        } else {
            None
        };
        let plain = matches!(kind, ParamKind::Normal | ParamKind::KeywordOnly);
        let default = if plain && self.eat(&TokenKind::Eq) {
            Some(self.parse_expr()?)
        } else {
            None
        };
        let end = annotation.as_ref().map_or(span, |ty| ty.span);
        Some(Param {
            name,
            annotation,
            default,
            kind,
            span: span.merge(end),
        })
    }

    fn parse_if(&mut self) -> Option<Stmt> {
        let start = self.expect(TokenKind::If, "`if`")?;
        let condition = self.parse_expr()?;
        let then_body = self.parse_suite()?;
        let mut elifs = Vec::new();
        while self.check(&TokenKind::Elif) {
            self.advance();
            let elif_cond = self.parse_expr()?;
            let elif_body = self.parse_suite()?;
            elifs.push((elif_cond, elif_body));
        }
        let else_body = if self.check(&TokenKind::Else) {
            self.advance();
            self.parse_suite()?
        } else {
            Vec::new()
        };
        let end = else_body
            .last()
            .or_else(|| elifs.last().and_then(|(_, body)| body.last()))
            .or_else(|| then_body.last())
            .map_or(start, |stmt| stmt.span);
        Some(Stmt {
            kind: StmtKind::If {
                condition,
                then_body,
                elifs,
                else_body,
            },
            span: start.merge(end),
        })
    }

    fn parse_while(&mut self) -> Option<Stmt> {
        let start = self.expect(TokenKind::While, "`while`")?;
        let condition = self.parse_expr()?;
        let body = self.parse_suite()?;
        let else_body = self.parse_loop_else()?;
        let end = else_body
            .last()
            .or_else(|| body.last())
            .map_or(start, |stmt| stmt.span);
        Some(Stmt {
            kind: StmtKind::While {
                condition,
                body,
                else_body,
            },
            span: start.merge(end),
        })
    }

    fn parse_for(&mut self) -> Option<Stmt> {
        let start = self.expect(TokenKind::For, "`for`")?;
        let target = self.parse_loop_target()?;
        self.expect(TokenKind::In, "`in`")?;
        let iter = self.parse_star_list()?;
        self.reject_lone_star(&iter)?;
        let body = self.parse_suite()?;
        let else_body = self.parse_loop_else()?;
        let end = else_body
            .last()
            .or_else(|| body.last())
            .map_or(start, |stmt| stmt.span);
        Some(Stmt {
            kind: StmtKind::For {
                target,
                iter,
                body,
                else_body,
            },
            span: start.merge(end),
        })
    }

    /// Parses the optional `else` block of a loop.
    fn parse_loop_else(&mut self) -> Option<Vec<Stmt>> {
        if self.eat(&TokenKind::Else) {
            self.parse_suite()
        } else {
            Some(Vec::new())
        }
    }

    fn parse_return(&mut self) -> Option<Stmt> {
        let start = self.expect(TokenKind::Return, "`return`")?;
        let value = if self.at_stmt_end() {
            None
        } else {
            let value = self.parse_star_list()?;
            self.reject_lone_star(&value)?;
            Some(value)
        };
        self.finish_stmt();
        let end = value.as_ref().map_or(start, |expr| expr.span);
        Some(Stmt {
            kind: StmtKind::Return(value),
            span: start.merge(end),
        })
    }

    fn parse_pass(&mut self) -> Option<Stmt> {
        let start = self.expect(TokenKind::Pass, "`pass`")?;
        self.finish_stmt();
        Some(Stmt {
            kind: StmtKind::Pass,
            span: start,
        })
    }

    fn parse_loop_target(&mut self) -> Option<Expr> {
        let first = self.parse_target_item()?;
        let target = self.finish_tuple(first, Self::parse_target_item)?;
        self.check_target(&target)?;
        Some(target)
    }

    /// Parses one target of a loop, which may collect the rest with `*`.
    fn parse_target_item(&mut self) -> Option<Expr> {
        if self.check(&TokenKind::Star) {
            let start = self.advance().span;
            let inner = self.parse_postfix()?;
            return Some(starred(start, inner));
        }
        self.parse_postfix()
    }

    fn parse_simple_stmt(&mut self) -> Option<Stmt> {
        if let TokenKind::Ident(name) = self.current().kind.clone()
            && matches!(self.peek_kind(1), TokenKind::Colon)
        {
            let name_span = self.advance().span;
            self.advance();
            let annotation = self.parse_type()?;
            if self.at_stmt_end() {
                self.finish_stmt();
                return Some(Stmt {
                    span: name_span.merge(annotation.span),
                    kind: StmtKind::Declare { name, annotation },
                });
            }
            let annotation = Some(annotation);
            self.expect(TokenKind::Eq, "`=`")?;
            let value = self.parse_expr_list()?;
            self.finish_stmt();
            return Some(Stmt {
                span: name_span.merge(value.span),
                kind: StmtKind::Assign {
                    name,
                    annotation,
                    value,
                },
            });
        }
        let expr = self.parse_star_list()?;
        if self.check(&TokenKind::Colon)
            && let ExprKind::Attr { target, name } = &expr.kind
        {
            let (target, name) = (target.clone(), name.clone());
            self.advance();
            let annotation = Some(self.parse_type()?);
            self.expect(TokenKind::Eq, "`=`")?;
            let value = self.parse_expr_list()?;
            self.finish_stmt();
            return Some(Stmt {
                span: expr.span.merge(value.span),
                kind: StmtKind::AssignAttr {
                    target: *target,
                    name,
                    annotation,
                    value,
                },
            });
        }
        if let TokenKind::OpEq(text) = self.current().kind {
            self.advance();
            let op = binary_op(text)?;
            if matches!(expr.kind, ExprKind::Tuple(_) | ExprKind::List(_)) {
                self.invalid_target(expr.span);
                return None;
            }
            self.reject_lone_star(&expr)?;
            self.check_target(&expr)?;
            let value = self.parse_expr_list()?;
            self.finish_stmt();
            return Some(Stmt {
                span: expr.span.merge(value.span),
                kind: StmtKind::AugAssign {
                    target: expr,
                    op,
                    value,
                },
            });
        }
        if !self.check(&TokenKind::Eq) {
            self.reject_lone_star(&expr)?;
            self.finish_stmt();
            return Some(Stmt {
                span: expr.span,
                kind: StmtKind::Expr(expr),
            });
        }
        let mut targets = vec![expr];
        let mut value = None;
        while self.eat(&TokenKind::Eq) {
            let next = self.parse_star_list()?;
            if let Some(previous) = value.replace(next) {
                targets.push(previous);
            }
        }
        let value = value?;
        self.reject_lone_star(&value)?;
        self.finish_stmt();
        for target in &targets {
            self.check_target(target)?;
        }
        let span = targets[0].span.merge(value.span);
        if targets.len() > 1 {
            return Some(Stmt {
                kind: StmtKind::Unpack { targets, value },
                span,
            });
        }
        let target = targets.pop()?;
        let kind = match target.kind {
            ExprKind::Name(name) => StmtKind::Assign {
                name,
                annotation: None,
                value,
            },
            ExprKind::Attr { target, name } => StmtKind::AssignAttr {
                target: *target,
                name,
                annotation: None,
                value,
            },
            ExprKind::Index { target, index } => StmtKind::AssignIndex {
                target: *target,
                index: *index,
                value,
            },
            _ => StmtKind::Unpack {
                targets: vec![target],
                value,
            },
        };
        Some(Stmt { kind, span })
    }

    fn check_target(&mut self, target: &Expr) -> Option<()> {
        match &target.kind {
            ExprKind::Name(_) | ExprKind::Attr { .. } => Some(()),
            ExprKind::Index { index, .. } if !matches!(index.kind, ExprKind::Slice { .. }) => {
                Some(())
            }
            ExprKind::Tuple(items) | ExprKind::List(items) if !items.is_empty() => {
                let mut stars = 0;
                for item in items {
                    if let ExprKind::Starred(inner) = &item.kind {
                        stars += 1;
                        if stars > 1 {
                            self.error(
                                ErrorCode::InvalidAssignTarget,
                                "multiple starred expressions in assignment",
                                item.span,
                            );
                            return None;
                        }
                        self.check_target(inner)?;
                    } else {
                        self.check_target(item)?;
                    }
                }
                Some(())
            }
            ExprKind::Starred(_) => {
                self.error(
                    ErrorCode::InvalidAssignTarget,
                    "starred assignment target must be in a list or tuple",
                    target.span,
                );
                None
            }
            _ => {
                self.invalid_target(target.span);
                None
            }
        }
    }

    fn invalid_target(&mut self, span: Span) {
        self.error(
            ErrorCode::InvalidAssignTarget,
            "invalid assignment target",
            span,
        );
    }

    /// Parses `:` and either an indented block or statements on the same line.
    fn parse_suite(&mut self) -> Option<Vec<Stmt>> {
        self.expect(TokenKind::Colon, "`:`")?;
        self.enter()?;
        let body = if self.check(&TokenKind::Newline) {
            self.parse_block()
        } else {
            self.parse_line()
        };
        self.depth -= 1;
        body
    }

    /// Parses statements separated by `;` up to the end of the line.
    fn parse_line(&mut self) -> Option<Vec<Stmt>> {
        let mut body = Vec::new();
        self.parse_simple_only(&mut body)?;
        while self.semicolon && !self.check(&TokenKind::Newline) && !self.at_eof() {
            self.parse_simple_only(&mut body)?;
        }
        Some(body)
    }

    fn parse_simple_only(&mut self, body: &mut Vec<Stmt>) -> Option<()> {
        if matches!(
            self.current().kind,
            TokenKind::Class
                | TokenKind::Def
                | TokenKind::Async
                | TokenKind::If
                | TokenKind::While
                | TokenKind::For
                | TokenKind::Try
                | TokenKind::With
                | TokenKind::At
        ) {
            self.error(
                ErrorCode::ExpectedToken,
                "expected newline before indented block",
                self.current_span(),
            );
            return None;
        }
        self.parse_stmt_into(body)
    }

    fn enter(&mut self) -> Option<()> {
        if self.depth >= MAX_DEPTH {
            self.error(
                ErrorCode::UnexpectedToken,
                "code is nested too deeply",
                self.current_span(),
            );
            return None;
        }
        self.depth += 1;
        Some(())
    }

    fn parse_block(&mut self) -> Option<Vec<Stmt>> {
        self.skip_newlines_required()?;
        self.expect(TokenKind::Indent, "indented block")?;
        let mut body = Vec::new();
        self.skip_newlines();
        while !self.check(&TokenKind::Dedent) && !self.at_eof() {
            if self.check(&TokenKind::Indent) {
                self.diagnostics.push(Diagnostic::error(
                    ErrorCode::UnexpectedToken,
                    "unexpected indent",
                    self.current_span(),
                ));
                self.advance();
                continue;
            }
            if self.parse_stmt_into(&mut body).is_none() {
                self.synchronize();
            }
            self.skip_newlines();
        }
        self.expect(TokenKind::Dedent, "end of indented block")?;
        if body.is_empty() {
            self.diagnostics.push(Diagnostic::error(
                ErrorCode::UnexpectedToken,
                "indented block cannot be empty",
                self.current_span(),
            ));
        }
        Some(body)
    }

    fn parse_type(&mut self) -> Option<TypeExpr> {
        let first = self.parse_single_type()?;
        if !self.check(&TokenKind::Pipe) {
            return Some(first);
        }
        let mut span = first.span;
        let mut members = vec![first];
        while self.eat(&TokenKind::Pipe) {
            let member = self.parse_single_type()?;
            span = span.merge(member.span);
            members.push(member);
        }
        Some(TypeExpr {
            kind: TypeExprKind::Union(members),
            span,
        })
    }

    /// Parses a type without `|`: `int`, `None`, `datetime.date`, or `dict[str, int]`.
    fn parse_single_type(&mut self) -> Option<TypeExpr> {
        let (mut name, mut start) = if self.check(&TokenKind::None) {
            ("None".to_string(), self.advance().span)
        } else {
            self.expect_ident("type name")?
        };
        while self.eat(&TokenKind::Dot) {
            let (part, span) = self.expect_ident("type name")?;
            name = format!("{name}.{part}");
            start = start.merge(span);
        }
        if !self.eat(&TokenKind::LBracket) {
            return Some(TypeExpr {
                kind: TypeExprKind::Name(name),
                span: start,
            });
        }
        let mut args = Vec::new();
        while !self.check(&TokenKind::RBracket) {
            args.push(if self.check(&TokenKind::Dot) {
                let mut span = self.current_span();
                for _ in 0..3 {
                    span = span.merge(self.expect(TokenKind::Dot, "`...`")?);
                }
                TypeExpr {
                    kind: TypeExprKind::Ellipsis,
                    span,
                }
            } else {
                self.parse_type()?
            });
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        let end = self.expect(TokenKind::RBracket, "`]`")?;
        Some(TypeExpr {
            kind: TypeExprKind::Generic { name, args },
            span: start.merge(end),
        })
    }

    /// Parses one expression, or several separated by commas as a tuple.
    fn parse_expr_list(&mut self) -> Option<Expr> {
        let first = self.parse_expr()?;
        self.finish_tuple(first, Self::parse_expr)
    }

    /// Like `parse_expr_list`, and an item may be `*iterable`.
    ///
    /// A single `*item` without a comma is returned as it is. The caller decides whether it is a
    /// target or an error.
    fn parse_star_list(&mut self) -> Option<Expr> {
        let first = self.parse_star_item()?;
        self.finish_tuple(first, Self::parse_star_item)
    }

    /// Parses an expression, or `*expression` for displays and targets.
    fn parse_star_item(&mut self) -> Option<Expr> {
        if !self.check(&TokenKind::Star) {
            return self.parse_expr();
        }
        let start = self.advance().span;
        self.enter()?;
        let inner = self.parse_binary(0);
        self.depth -= 1;
        Some(starred(start, inner?))
    }

    /// Reports a `*item` that is not part of a display or a target.
    fn reject_lone_star(&mut self, expr: &Expr) -> Option<()> {
        if matches!(expr.kind, ExprKind::Starred(_)) {
            self.error(
                ErrorCode::UnexpectedToken,
                "can't use starred expression here",
                expr.span,
            );
            return None;
        }
        Some(())
    }

    fn finish_tuple(
        &mut self,
        first: Expr,
        mut item: impl FnMut(&mut Self) -> Option<Expr>,
    ) -> Option<Expr> {
        if !self.check(&TokenKind::Comma) {
            return Some(first);
        }
        let start = first.span;
        let mut end = start;
        let mut items = vec![first];
        while self.check(&TokenKind::Comma) {
            end = self.advance().span;
            if self.at_stmt_end()
                || matches!(
                    self.current().kind,
                    TokenKind::RParen | TokenKind::Eq | TokenKind::In | TokenKind::Colon
                )
            {
                break;
            }
            let next = item(self)?;
            end = next.span;
            items.push(next);
        }
        Some(Expr {
            kind: ExprKind::Tuple(items),
            span: start.merge(end),
        })
    }

    fn comma_list<T>(
        &mut self,
        end: &TokenKind,
        mut item: impl FnMut(&mut Self) -> Option<T>,
    ) -> Option<Vec<T>> {
        let mut items = Vec::new();
        while !self.check(end) {
            items.push(item(self)?);
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        Some(items)
    }

    fn parse_expr(&mut self) -> Option<Expr> {
        self.enter()?;
        let expr = self.parse_conditional();
        self.depth -= 1;
        expr
    }

    fn parse_conditional(&mut self) -> Option<Expr> {
        if self.check(&TokenKind::Lambda) {
            let start = self.advance().span;
            let params = self.parse_params(&TokenKind::Colon, false)?;
            self.expect(TokenKind::Colon, "`:`")?;
            let body = self.parse_expr()?;
            return Some(Expr {
                span: start.merge(body.span),
                kind: ExprKind::Lambda {
                    params,
                    body: Box::new(body),
                },
            });
        }
        let then = self.parse_or()?;
        if !self.eat(&TokenKind::If) {
            return Some(then);
        }
        let condition = self.parse_or()?;
        self.expect(TokenKind::Else, "`else`")?;
        let otherwise = self.parse_expr()?;
        Some(Expr {
            span: then.span.merge(otherwise.span),
            kind: ExprKind::IfElse {
                condition: Box::new(condition),
                then: Box::new(then),
                otherwise: Box::new(otherwise),
            },
        })
    }

    fn parse_or(&mut self) -> Option<Expr> {
        let mut left = self.parse_and()?;
        while self.check(&TokenKind::Or) {
            self.advance();
            let right = self.parse_and()?;
            let span = left.span.merge(right.span);
            left = Expr {
                kind: ExprKind::Logical {
                    left: Box::new(left),
                    op: LogicalOp::Or,
                    right: Box::new(right),
                },
                span,
            };
        }
        Some(left)
    }

    fn parse_and(&mut self) -> Option<Expr> {
        let mut left = self.parse_not()?;
        while self.check(&TokenKind::And) {
            self.advance();
            let right = self.parse_not()?;
            let span = left.span.merge(right.span);
            left = Expr {
                kind: ExprKind::Logical {
                    left: Box::new(left),
                    op: LogicalOp::And,
                    right: Box::new(right),
                },
                span,
            };
        }
        Some(left)
    }

    fn parse_not(&mut self) -> Option<Expr> {
        if self.check(&TokenKind::Not) {
            let start = self.advance().span;
            self.enter()?;
            let expr = self.parse_not();
            self.depth -= 1;
            let expr = expr?;
            return Some(Expr {
                span: start.merge(expr.span),
                kind: ExprKind::Unary {
                    op: UnaryOp::Not,
                    expr: Box::new(expr),
                },
            });
        }
        self.parse_comparison()
    }

    fn parse_comparison(&mut self) -> Option<Expr> {
        let first = self.parse_binary(0)?;
        let mut rest = Vec::new();
        while let Some(op) = self.comparison_op() {
            rest.push((op, self.parse_binary(0)?));
        }
        if rest.len() > 1 {
            let end = rest.last().map_or(first.span, |(_, expr)| expr.span);
            return Some(Expr {
                span: first.span.merge(end),
                kind: ExprKind::Chain {
                    first: Box::new(first),
                    rest,
                },
            });
        }
        match rest.pop() {
            Some((op, right)) => Some(binary(first, op, right)),
            None => Some(first),
        }
    }

    /// Parses left-associative operators at or above `level`.
    fn parse_binary(&mut self, level: usize) -> Option<Expr> {
        if level == LEVELS.len() {
            return self.parse_unary();
        }
        let mut left = self.parse_binary(level + 1)?;
        while let Some((_, op)) = LEVELS[level].iter().find(|(kind, _)| self.check(kind)) {
            self.advance();
            let right = self.parse_binary(level + 1)?;
            left = binary(left, *op, right);
        }
        Some(left)
    }

    fn parse_unary(&mut self) -> Option<Expr> {
        self.enter()?;
        let expr = self.parse_unary_inner();
        self.depth -= 1;
        expr
    }

    fn parse_unary_inner(&mut self) -> Option<Expr> {
        let op = match self.current().kind {
            TokenKind::Plus => UnaryOp::Plus,
            TokenKind::Minus => UnaryOp::Minus,
            TokenKind::Tilde => UnaryOp::Invert,
            _ => return self.parse_power(),
        };
        let start = self.advance().span;
        let expr = self.parse_unary()?;
        Some(Expr {
            span: start.merge(expr.span),
            kind: ExprKind::Unary {
                op,
                expr: Box::new(expr),
            },
        })
    }

    fn parse_power(&mut self) -> Option<Expr> {
        let base = if self.check(&TokenKind::Await) {
            let start = self.advance().span;
            let expr = self.parse_postfix()?;
            Expr {
                span: start.merge(expr.span),
                kind: ExprKind::Await(Box::new(expr)),
            }
        } else {
            self.parse_postfix()?
        };
        if self.eat(&TokenKind::StarStar) {
            let exponent = self.parse_unary()?;
            return Some(binary(base, BinaryOp::Pow, exponent));
        }
        Some(base)
    }

    fn parse_postfix(&mut self) -> Option<Expr> {
        let mut expr = self.parse_primary()?;
        loop {
            if self.eat(&TokenKind::LParen) {
                let args = self.parse_args()?;
                let end = self.expect(TokenKind::RParen, "`)`")?;
                expr = Expr {
                    span: expr.span.merge(end),
                    kind: ExprKind::Call {
                        callee: Box::new(expr),
                        args,
                    },
                };
            } else if self.eat(&TokenKind::LBracket) {
                let index = self.parse_subscript()?;
                let end = self.expect(TokenKind::RBracket, "`]`")?;
                expr = Expr {
                    span: expr.span.merge(end),
                    kind: ExprKind::Index {
                        target: Box::new(expr),
                        index: Box::new(index),
                    },
                };
            } else if self.eat(&TokenKind::Dot) {
                let (name, span) = self.expect_ident("attribute name")?;
                expr = Expr {
                    span: expr.span.merge(span),
                    kind: ExprKind::Attr {
                        target: Box::new(expr),
                        name,
                    },
                };
            } else {
                break;
            }
        }
        Some(expr)
    }

    fn parse_args(&mut self) -> Option<Vec<Arg>> {
        let mut args: Vec<Arg> = Vec::new();
        while !self.check(&TokenKind::RParen) {
            let start = self.current_span();
            let arg = if self.eat(&TokenKind::Star) {
                Arg::Star(self.parse_expr()?)
            } else if self.eat(&TokenKind::StarStar) {
                Arg::DoubleStar(self.parse_expr()?)
            } else if let TokenKind::Ident(name) = self.current().kind.clone()
                && matches!(self.peek_kind(1), TokenKind::Eq)
            {
                self.advance();
                self.advance();
                Arg::Keyword(name, self.parse_expr()?)
            } else {
                let expr = self.parse_expr()?;
                if args.is_empty() && self.at_clause() {
                    let clauses = self.parse_clauses()?;
                    Arg::Positional(comprehension(ComprehensionKind::List, expr, None, clauses))
                } else {
                    Arg::Positional(expr)
                }
            };
            let keyword_before = args
                .iter()
                .any(|arg| matches!(arg, Arg::Keyword(..) | Arg::DoubleStar(_)));
            let repeated = matches!(&arg, Arg::Keyword(name, _) if args.iter().any(
                |other| matches!(other, Arg::Keyword(existing, _) if existing == name)
            ));
            if repeated || (keyword_before && matches!(arg, Arg::Positional(_))) {
                self.error(
                    ErrorCode::UnexpectedToken,
                    if repeated {
                        "keyword argument repeated"
                    } else {
                        "positional argument follows keyword argument"
                    },
                    start,
                );
                return None;
            }
            args.push(arg);
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        Some(args)
    }

    fn parse_subscript(&mut self) -> Option<Expr> {
        let start = self.current_span();
        let lower = self.parse_slice_bound()?;
        if !self.eat(&TokenKind::Colon) {
            let Some(index) = lower else {
                self.error(ErrorCode::UnexpectedToken, "expected an index", start);
                return None;
            };
            return self.finish_tuple(*index, Self::parse_expr);
        }
        let upper = self.parse_slice_bound()?;
        let step = if self.eat(&TokenKind::Colon) {
            self.parse_slice_bound()?
        } else {
            None
        };
        Some(Expr {
            kind: ExprKind::Slice { lower, upper, step },
            span: start.merge(self.current_span()),
        })
    }

    /// Outer `None` is a parse error, inner `None` is an omitted bound.
    #[allow(clippy::option_option)]
    fn parse_slice_bound(&mut self) -> Option<Option<Box<Expr>>> {
        if matches!(self.current().kind, TokenKind::Colon | TokenKind::RBracket) {
            return Some(None);
        }
        Some(Some(Box::new(self.parse_expr()?)))
    }

    fn at_clause(&self) -> bool {
        self.check(&TokenKind::For)
    }

    fn parse_clauses(&mut self) -> Option<Vec<Clause>> {
        let mut clauses = Vec::new();
        while self.eat(&TokenKind::For) {
            let target = self.parse_loop_target()?;
            self.expect(TokenKind::In, "`in`")?;
            let iter = self.parse_or()?;
            let mut filters = Vec::new();
            while self.eat(&TokenKind::If) {
                filters.push(self.parse_or()?);
            }
            clauses.push(Clause {
                target,
                iter,
                filters,
            });
        }
        Some(clauses)
    }

    fn parse_primary(&mut self) -> Option<Expr> {
        let token = self.current().clone();
        let kind = match token.kind {
            TokenKind::Int(value) => ExprKind::Int(value),
            TokenKind::BigInt(value) => ExprKind::BigInt(value),
            TokenKind::Float(value) => ExprKind::Float(value),
            TokenKind::True => ExprKind::Bool(true),
            TokenKind::False => ExprKind::Bool(false),
            TokenKind::None => ExprKind::None,
            TokenKind::Ident(name) => ExprKind::Name(name),
            TokenKind::String(_) | TokenKind::Format(_) => return self.parse_strings(),
            TokenKind::Bytes(_) => return self.parse_bytes(),
            TokenKind::LParen => return self.parse_parens(),
            TokenKind::LBracket => return self.parse_list(),
            TokenKind::LBrace => return self.parse_braces(),
            TokenKind::Yield => {
                self.error(
                    ErrorCode::UnexpectedToken,
                    "generators (`yield`) are not supported yet",
                    token.span,
                );
                return None;
            }
            _ => {
                self.error(
                    ErrorCode::UnexpectedToken,
                    format!("unexpected {}", token.kind.describe()),
                    token.span,
                );
                return None;
            }
        };
        self.advance();
        Some(Expr {
            kind,
            span: token.span,
        })
    }

    /// Parses adjacent string literals as one value.
    fn parse_strings(&mut self) -> Option<Expr> {
        let start = self.current_span();
        let mut end = start;
        let mut parts: Vec<FormatPart> = Vec::new();
        let mut format = false;
        loop {
            match self.current().kind.clone() {
                TokenKind::String(text) => push_text(&mut parts, text),
                TokenKind::Format(tokens) => {
                    format = true;
                    for token in tokens {
                        match token {
                            FormatToken::Text(text) => push_text(&mut parts, text),
                            FormatToken::Value {
                                source,
                                offset,
                                repr,
                                spec,
                            } => parts.push(FormatPart::Value {
                                expr: self.parse_embedded(&source, offset)?,
                                repr,
                                spec,
                            }),
                        }
                    }
                }
                _ => break,
            }
            end = self.advance().span;
        }
        let kind = if format {
            ExprKind::Format(parts)
        } else {
            ExprKind::String(match parts.pop() {
                Some(FormatPart::Text(text)) => text,
                _ => String::new(),
            })
        };
        Some(Expr {
            kind,
            span: start.merge(end),
        })
    }

    /// Parses adjacent bytes literals as one value.
    fn parse_bytes(&mut self) -> Option<Expr> {
        let start = self.current_span();
        let mut end = start;
        let mut value = Vec::new();
        while let TokenKind::Bytes(part) = &self.current().kind {
            value.extend_from_slice(part);
            end = self.advance().span;
        }
        if let TokenKind::String(_) | TokenKind::Format(_) = self.current().kind {
            let span = self.current_span();
            self.error(
                ErrorCode::UnexpectedToken,
                "bytes and strings cannot be joined",
                span,
            );
            return None;
        }
        Some(Expr {
            kind: ExprKind::Bytes(value),
            span: start.merge(end),
        })
    }

    fn parse_embedded(&mut self, source: &str, offset: u32) -> Option<Expr> {
        self.enter()?;
        let lexed = lex_expression(source, offset);
        let mut inner = Self::new(lexed.tokens);
        inner.diagnostics = lexed.diagnostics;
        inner.depth = self.depth;
        let expr = inner.parse_expr_list();
        if expr.is_some() && !inner.at_eof() {
            let message = format!("unexpected {}", inner.current().kind.describe());
            let span = inner.current_span();
            inner.error(ErrorCode::UnexpectedToken, message, span);
        }
        for diagnostic in inner.diagnostics.into_diagnostics() {
            self.diagnostics.push(diagnostic);
        }
        self.depth -= 1;
        expr
    }

    fn parse_parens(&mut self) -> Option<Expr> {
        let start = self.expect(TokenKind::LParen, "`(`")?;
        if self.check(&TokenKind::RParen) {
            let end = self.advance().span;
            return Some(Expr {
                kind: ExprKind::Tuple(Vec::new()),
                span: start.merge(end),
            });
        }
        let expr = self.parse_star_item()?;
        let mut expr = if self.at_clause() {
            self.reject_star_element(&expr)?;
            let clauses = self.parse_clauses()?;
            comprehension(ComprehensionKind::List, expr, None, clauses)
        } else {
            let tuple = self.finish_tuple(expr, Self::parse_star_item)?;
            self.reject_lone_star(&tuple)?;
            tuple
        };
        let end = self.expect(TokenKind::RParen, "`)`")?;
        if matches!(expr.kind, ExprKind::Tuple(_)) {
            expr.span = start.merge(end);
        }
        Some(expr)
    }

    fn parse_braces(&mut self) -> Option<Expr> {
        let start = self.expect(TokenKind::LBrace, "`{`")?;
        if self.check(&TokenKind::RBrace) {
            let end = self.advance().span;
            return Some(Expr {
                kind: ExprKind::Dict(Vec::new()),
                span: start.merge(end),
            });
        }
        let (first, mapping) = self.parse_brace_entry()?;
        let mut expr = if mapping.is_some() || self.check(&TokenKind::Colon) {
            let (key, value) = self.finish_dict_entry(first, mapping)?;
            if self.at_clause() {
                if matches!(key.kind, ExprKind::DictSpread) {
                    self.error(
                        ErrorCode::UnexpectedToken,
                        "dict unpacking cannot be used in dict comprehension",
                        key.span,
                    );
                    return None;
                }
                let clauses = self.parse_clauses()?;
                comprehension(ComprehensionKind::Dict, key, Some(value), clauses)
            } else {
                let mut pairs = vec![(key, value)];
                if self.eat(&TokenKind::Comma) {
                    pairs.extend(self.comma_list(&TokenKind::RBrace, |parser| {
                        let (key, mapping) = parser.parse_brace_entry()?;
                        parser.finish_dict_entry(key, mapping)
                    })?);
                }
                Expr {
                    kind: ExprKind::Dict(pairs),
                    span: start,
                }
            }
        } else if self.at_clause() {
            self.reject_star_element(&first)?;
            let clauses = self.parse_clauses()?;
            comprehension(ComprehensionKind::Set, first, None, clauses)
        } else {
            let mut items = vec![first];
            if self.eat(&TokenKind::Comma) {
                items.extend(self.comma_list(&TokenKind::RBrace, Self::parse_star_item)?);
            }
            Expr {
                kind: ExprKind::Set(items),
                span: start,
            }
        };
        let end = self.expect(TokenKind::RBrace, "`}`")?;
        expr.span = start.merge(end);
        Some(expr)
    }

    /// Parses a key, a set item, or `**mapping` inside braces.
    ///
    /// Only `**mapping` has a second part: it comes back as `DictSpread` and the mapping.
    fn parse_brace_entry(&mut self) -> Option<(Expr, Option<Expr>)> {
        if !self.check(&TokenKind::StarStar) {
            return Some((self.parse_star_item()?, None));
        }
        let start = self.advance().span;
        let mapping = self.parse_binary(0)?;
        let key = Expr {
            kind: ExprKind::DictSpread,
            span: start,
        };
        Some((key, Some(mapping)))
    }

    /// Parses `: value` behind a key. The entry `**mapping` is complete already.
    fn finish_dict_entry(&mut self, key: Expr, mapping: Option<Expr>) -> Option<(Expr, Expr)> {
        if let Some(mapping) = mapping {
            return Some((key, mapping));
        }
        self.reject_lone_star(&key)?;
        self.expect(TokenKind::Colon, "`:`")?;
        Some((key, self.parse_expr()?))
    }

    /// Reports `*item` as the element of a comprehension.
    fn reject_star_element(&mut self, element: &Expr) -> Option<()> {
        if matches!(element.kind, ExprKind::Starred(_)) {
            self.error(
                ErrorCode::UnexpectedToken,
                "iterable unpacking cannot be used in comprehension",
                element.span,
            );
            return None;
        }
        Some(())
    }

    fn parse_list(&mut self) -> Option<Expr> {
        let start = self.expect(TokenKind::LBracket, "`[`")?;
        let mut items = Vec::new();
        if !self.check(&TokenKind::RBracket) {
            let first = self.parse_star_item()?;
            if self.at_clause() {
                self.reject_star_element(&first)?;
                let clauses = self.parse_clauses()?;
                let end = self.expect(TokenKind::RBracket, "`]`")?;
                let mut expr = comprehension(ComprehensionKind::List, first, None, clauses);
                expr.span = start.merge(end);
                return Some(expr);
            }
            items.push(first);
            if self.eat(&TokenKind::Comma) {
                items.extend(self.comma_list(&TokenKind::RBracket, Self::parse_star_item)?);
            }
        }
        let end = self.expect(TokenKind::RBracket, "`]`")?;
        Some(Expr {
            kind: ExprKind::List(items),
            span: start.merge(end),
        })
    }

    /// Consumes a comparison operator, including `not in` and `is not`.
    fn comparison_op(&mut self) -> Option<BinaryOp> {
        let op = match self.current().kind {
            TokenKind::EqEq => BinaryOp::Eq,
            TokenKind::BangEq => BinaryOp::NotEq,
            TokenKind::Lt => BinaryOp::Lt,
            TokenKind::LtEq => BinaryOp::LtEq,
            TokenKind::Gt => BinaryOp::Gt,
            TokenKind::GtEq => BinaryOp::GtEq,
            TokenKind::In => BinaryOp::In,
            TokenKind::Is => BinaryOp::Is,
            TokenKind::Not if matches!(self.peek_kind(1), TokenKind::In) => {
                self.advance();
                BinaryOp::NotIn
            }
            _ => return None,
        };
        self.advance();
        if op == BinaryOp::Is && self.eat(&TokenKind::Not) {
            return Some(BinaryOp::IsNot);
        }
        Some(op)
    }

    /// Requires the statement to end here, so `x = 1 2` is an error.
    fn finish_stmt(&mut self) {
        self.semicolon = self.eat(&TokenKind::Semicolon);
        if self.semicolon || self.eat(&TokenKind::Newline) || self.at_stmt_end() {
            return;
        }
        self.error(
            ErrorCode::ExpectedToken,
            format!(
                "expected end of line, found {}",
                self.current().kind.describe()
            ),
            self.current_span(),
        );
        self.synchronize();
    }

    fn eat(&mut self, kind: &TokenKind) -> bool {
        let found = self.check(kind);
        if found {
            self.advance();
        }
        found
    }

    fn error(&mut self, code: ErrorCode, message: impl Into<String>, span: Span) {
        self.diagnostics
            .push(Diagnostic::error(code, message, span));
    }

    fn skip_newlines(&mut self) {
        while self.check(&TokenKind::Newline) {
            self.advance();
        }
    }

    fn skip_newlines_required(&mut self) -> Option<()> {
        if self.check(&TokenKind::Newline) {
            self.skip_newlines();
            Some(())
        } else {
            self.diagnostics.push(Diagnostic::error(
                ErrorCode::ExpectedToken,
                "expected newline before indented block",
                self.current_span(),
            ));
            None
        }
    }

    fn synchronize(&mut self) {
        while !self.at_eof() && !self.check(&TokenKind::Newline) && !self.check(&TokenKind::Dedent)
        {
            self.advance();
        }
        if self.check(&TokenKind::Newline) {
            self.advance();
        }
    }

    fn expect(&mut self, kind: TokenKind, expected: &str) -> Option<Span> {
        if self.check(&kind) {
            Some(self.advance().span)
        } else {
            self.diagnostics.push(Diagnostic::error(
                ErrorCode::ExpectedToken,
                format!(
                    "expected {expected}, found {}",
                    self.current().kind.describe()
                ),
                self.current_span(),
            ));
            None
        }
    }

    fn expect_ident(&mut self, expected: &str) -> Option<(String, Span)> {
        if let TokenKind::Ident(name) = self.current().kind.clone() {
            let span = self.advance().span;
            Some((name, span))
        } else {
            self.diagnostics.push(Diagnostic::error(
                ErrorCode::ExpectedToken,
                format!(
                    "expected {expected}, found {}",
                    self.current().kind.describe()
                ),
                self.current_span(),
            ));
            None
        }
    }

    fn at_stmt_end(&self) -> bool {
        matches!(
            self.current().kind,
            TokenKind::Newline | TokenKind::Semicolon | TokenKind::Dedent | TokenKind::Eof
        )
    }

    fn check(&self, kind: &TokenKind) -> bool {
        std::mem::discriminant(&self.current().kind) == std::mem::discriminant(kind)
    }

    fn peek_kind(&self, offset: usize) -> TokenKind {
        self.tokens
            .get(self.index + offset)
            .map_or(TokenKind::Eof, |token| token.kind.clone())
    }

    fn current(&self) -> &Token {
        self.tokens.get(self.index).unwrap_or(&self.eof)
    }

    /// The span from `start` to the last token read.
    fn span_from(&self, start: Span) -> Span {
        self.index
            .checked_sub(1)
            .and_then(|last| self.tokens.get(last))
            .map_or(start, |token| start.merge(token.span))
    }

    fn current_span(&self) -> Span {
        self.current().span
    }

    fn advance(&mut self) -> Token {
        let token = self.current().clone();
        if !self.at_eof() {
            self.index += 1;
        }
        token
    }

    fn at_eof(&self) -> bool {
        matches!(self.current().kind, TokenKind::Eof)
    }
}

/// Binary operators from loosest to tightest.
const LEVELS: [&[(TokenKind, BinaryOp)]; 6] = [
    &[(TokenKind::Pipe, BinaryOp::BitOr)],
    &[(TokenKind::Caret, BinaryOp::BitXor)],
    &[(TokenKind::Amp, BinaryOp::BitAnd)],
    &[
        (TokenKind::LtLt, BinaryOp::Shl),
        (TokenKind::GtGt, BinaryOp::Shr),
    ],
    &[
        (TokenKind::Plus, BinaryOp::Add),
        (TokenKind::Minus, BinaryOp::Sub),
    ],
    &[
        (TokenKind::Star, BinaryOp::Mul),
        (TokenKind::Slash, BinaryOp::Div),
        (TokenKind::SlashSlash, BinaryOp::FloorDiv),
        (TokenKind::Percent, BinaryOp::Mod),
    ],
];

fn binary_op(text: &str) -> Option<BinaryOp> {
    Some(match text {
        "+" => BinaryOp::Add,
        "-" => BinaryOp::Sub,
        "*" => BinaryOp::Mul,
        "/" => BinaryOp::Div,
        "//" => BinaryOp::FloorDiv,
        "%" => BinaryOp::Mod,
        "**" => BinaryOp::Pow,
        "&" => BinaryOp::BitAnd,
        "|" => BinaryOp::BitOr,
        "^" => BinaryOp::BitXor,
        "<<" => BinaryOp::Shl,
        ">>" => BinaryOp::Shr,
        _ => return None,
    })
}

fn starred(start: Span, inner: Expr) -> Expr {
    Expr {
        span: start.merge(inner.span),
        kind: ExprKind::Starred(Box::new(inner)),
    }
}

fn binary(left: Expr, op: BinaryOp, right: Expr) -> Expr {
    Expr {
        span: left.span.merge(right.span),
        kind: ExprKind::Binary {
            left: Box::new(left),
            op,
            right: Box::new(right),
        },
    }
}

fn comprehension(
    kind: ComprehensionKind,
    element: Expr,
    value: Option<Expr>,
    clauses: Vec<Clause>,
) -> Expr {
    let end = clauses.last().map_or(element.span, |clause| {
        clause
            .filters
            .last()
            .map_or(clause.iter.span, |filter| filter.span)
    });
    Expr {
        span: element.span.merge(end),
        kind: ExprKind::Comprehension {
            kind,
            element: Box::new(element),
            value: value.map(Box::new),
            clauses,
        },
    }
}

fn push_text(parts: &mut Vec<FormatPart>, text: String) {
    if let Some(FormatPart::Text(last)) = parts.last_mut() {
        last.push_str(&text);
    } else {
        parts.push(FormatPart::Text(text));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rsl_diagnostics::{SourceFile, render_diagnostics_plain};

    #[test]
    fn parses_annotated_function() {
        let source = "def add(a: int, b: int) -> int:\n    return a + b\n";
        let output = parse(source);
        assert!(!output.diagnostics.has_errors());
        insta::assert_snapshot!(output.module.dump());
    }

    fn dump(source: &str) -> String {
        let output = parse(source);
        assert!(!output.diagnostics.has_errors(), "{source}");
        output.module.dump()
    }

    fn first_error(source: &str) -> String {
        let output = parse(source);
        output
            .diagnostics
            .diagnostics()
            .first()
            .map_or_default(|diagnostic| diagnostic.message.clone())
    }

    #[test]
    fn parses_starred_targets() {
        let source = "a, *rest = xs\n*init, last = xs\n[a, *b] = xs\n(a, *b), c = xs\n\
                      x = a, *b = xs\nfor a, *b in pairs:\n    pass\nwith f() as (a, *b):\n    pass\n\
                      c = [b for a, *b in pairs]\n*a, = xs\n";
        insta::assert_snapshot!(dump(source));
    }

    #[test]
    fn parses_starred_displays() {
        let source = "[1, *xs, 2]\n(*a, *b)\n(*a,)\n{*a, 1}\nx = *a, *b\n\
                      {**d1, \"k\": 1, **d2}\nfor x in *a, *b:\n    pass\n\
                      def f():\n    return *a, b\n";
        insta::assert_snapshot!(dump(source));
    }

    #[test]
    fn parses_loop_else() {
        let source = "for x in xs:\n    pass\nelse:\n    y = 1\n\
                      while c:\n    break\nelse:\n    z = 2\n\
                      while c:\n    while d:\n        pass\n    else:\n        pass\n";
        insta::assert_snapshot!(dump(source));
    }

    #[test]
    fn rejects_misplaced_stars() {
        let cases = [
            (
                "a, *b, *c = xs\n",
                "multiple starred expressions in assignment",
            ),
            (
                "*a = xs\n",
                "starred assignment target must be in a list or tuple",
            ),
            (
                "for *a in xs:\n    pass\n",
                "starred assignment target must be in a list or tuple",
            ),
            ("x = *a\n", "can't use starred expression here"),
            ("*a\n", "can't use starred expression here"),
            ("(*a)\n", "can't use starred expression here"),
            ("return *a\n", "can't use starred expression here"),
            (
                "[*a for a in xs]\n",
                "iterable unpacking cannot be used in comprehension",
            ),
            (
                "{**a for a in xs}\n",
                "dict unpacking cannot be used in dict comprehension",
            ),
            ("*a += 1\n", "can't use starred expression here"),
        ];
        for (source, message) in cases {
            assert_eq!(first_error(source), message, "{source}");
        }
    }

    #[test]
    fn import_list_makes_one_statement_per_name() {
        let output = parse("import json, os as system, app.users\n");
        assert!(!output.diagnostics.has_errors());
        let names: Vec<(String, Option<String>)> = output
            .module
            .body
            .iter()
            .filter_map(|stmt| match &stmt.kind {
                StmtKind::Import { module, alias } => Some((module.clone(), alias.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(
            names,
            [
                ("json".to_string(), None),
                ("os".to_string(), Some("system".to_string())),
                ("app.users".to_string(), None),
            ]
        );
        let spans: Vec<_> = output.module.body.iter().map(|stmt| stmt.span).collect();
        assert!(spans.windows(2).all(|pair| pair[0] != pair[1]));
    }

    #[test]
    fn import_list_in_blocks_and_lines() {
        let source = "if x: import a, b; import c\ndef f():\n    import d, e as f\n";
        let output = parse(source);
        assert!(!output.diagnostics.has_errors());
    }

    #[test]
    fn import_list_rejects_trailing_comma() {
        let output = parse("import json,\n");
        assert!(output.diagnostics.has_errors());
    }

    #[test]
    fn reports_unexpected_token() {
        let source = "def :\n    pass\n";
        let output = parse(source);
        assert!(output.diagnostics.has_errors());
        let file = SourceFile::new("bad.rspy", source);
        insta::assert_snapshot!(render_diagnostics_plain(
            &file,
            output.diagnostics.diagnostics()
        ));
    }
}
