//! Recursive-descent parser with Pratt expressions.

use rsl_ast::{
    BinaryOp, ClassDef, ExceptHandler, Expr, ExprKind, FunctionDef, LogicalOp, Module, Param, Stmt,
    StmtKind, TypeExpr, UnaryOp,
};
use rsl_diagnostics::{Diagnostic, DiagnosticBag, ErrorCode, Span};
use rsl_lexer::{Token, TokenKind, lex};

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
            if let Some(stmt) = self.parse_stmt() {
                body.push(stmt);
            } else {
                self.synchronize();
            }
            self.skip_newlines();
        }
        Module {
            body,
            span: start.merge(self.current_span()),
        }
    }

    fn parse_stmt(&mut self) -> Option<Stmt> {
        match &self.current().kind {
            TokenKind::Class => self.parse_class(),
            TokenKind::Def => self.parse_function(false),
            TokenKind::Async => self.parse_async_function(),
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
            TokenKind::Import => self.parse_import(),
            TokenKind::From => self.parse_import_from(),
            _ => self.parse_simple_stmt(),
        }
    }

    fn parse_class(&mut self) -> Option<Stmt> {
        let start = self.expect(TokenKind::Class, "`class`")?;
        let (name, name_span) = self.expect_ident("class name")?;
        let mut bases = Vec::new();
        if self.check(&TokenKind::LParen) {
            self.advance();
            if !self.check(&TokenKind::RParen) {
                loop {
                    let (base, _) = self.expect_ident("base class name")?;
                    bases.push(base);
                    if self.check(&TokenKind::Comma) {
                        self.advance();
                        if self.check(&TokenKind::RParen) {
                            break;
                        }
                        continue;
                    }
                    break;
                }
            }
            self.expect(TokenKind::RParen, "`)`")?;
        }
        self.expect(TokenKind::Colon, "`:`")?;
        let body = self.parse_block()?;
        let span = start.merge(body.last().map_or(name_span, |stmt| stmt.span));
        Some(Stmt {
            kind: StmtKind::Class(ClassDef {
                name,
                bases,
                body,
                span,
            }),
            span,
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
        self.expect(TokenKind::Colon, "`:`")?;
        let body = self.parse_block()?;
        let mut handlers = Vec::new();
        while self.check(&TokenKind::Except) {
            let except_start = self.advance().span;
            let (type_name, alias) = if self.at_stmt_end() || self.check(&TokenKind::Colon) {
                (None, None)
            } else {
                let (type_name, _) = self.expect_ident("exception type")?;
                let alias = if self.check(&TokenKind::As) {
                    self.advance();
                    Some(self.expect_ident("exception name")?.0)
                } else {
                    None
                };
                (Some(type_name), alias)
            };
            self.expect(TokenKind::Colon, "`:`")?;
            let handler_body = self.parse_block()?;
            let span =
                except_start.merge(handler_body.last().map_or(except_start, |stmt| stmt.span));
            handlers.push(ExceptHandler {
                type_name,
                alias,
                body: handler_body,
                span,
            });
        }
        let finally_body = if self.check(&TokenKind::Finally) {
            self.advance();
            self.expect(TokenKind::Colon, "`:`")?;
            self.parse_block()?
        } else {
            Vec::new()
        };
        if handlers.is_empty() && finally_body.is_empty() {
            self.diagnostics.push(Diagnostic::error(
                ErrorCode::ExpectedToken,
                "expected `except` or `finally`",
                start,
            ));
        }
        Some(Stmt {
            kind: StmtKind::Try {
                body,
                handlers,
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

    fn parse_import(&mut self) -> Option<Stmt> {
        let start = self.expect(TokenKind::Import, "`import`")?;
        let module = self.parse_module_path()?;
        let alias = if self.check(&TokenKind::As) {
            self.advance();
            Some(self.expect_ident("import alias")?.0)
        } else {
            None
        };
        self.finish_stmt();
        Some(Stmt {
            kind: StmtKind::Import { module, alias },
            span: start,
        })
    }

    fn parse_import_from(&mut self) -> Option<Stmt> {
        let start = self.expect(TokenKind::From, "`from`")?;
        let module = self.parse_module_path()?;
        self.expect(TokenKind::Import, "`import`")?;
        let mut names = Vec::new();
        loop {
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

    fn parse_async_function(&mut self) -> Option<Stmt> {
        let start = self.expect(TokenKind::Async, "`async`")?;
        let mut stmt = self.parse_function(true)?;
        stmt.span = start.merge(stmt.span);
        Some(stmt)
    }

    fn parse_function(&mut self, is_async: bool) -> Option<Stmt> {
        let start = self.expect(TokenKind::Def, "`def`")?;
        let (name, name_span) = self.expect_ident("function name")?;
        self.expect(TokenKind::LParen, "`(`")?;
        let mut params = Vec::new();
        if !self.check(&TokenKind::RParen) {
            loop {
                params.push(self.parse_param()?);
                if self.check(&TokenKind::Comma) {
                    self.advance();
                    if self.check(&TokenKind::RParen) {
                        break;
                    }
                    continue;
                }
                break;
            }
        }
        self.expect(TokenKind::RParen, "`)`")?;
        let return_type = if self.check(&TokenKind::Arrow) {
            self.advance();
            Some(self.parse_type()?)
        } else {
            None
        };
        self.expect(TokenKind::Colon, "`:`")?;
        let body = self.parse_block()?;
        let span = start.merge(body.last().map_or(name_span, |stmt| stmt.span));
        Some(Stmt {
            kind: StmtKind::Function(FunctionDef {
                name,
                params,
                return_type,
                body,
                span,
                is_async,
            }),
            span,
        })
    }

    fn parse_param(&mut self) -> Option<Param> {
        let (name, span) = self.expect_ident("parameter name")?;
        let annotation = if self.check(&TokenKind::Colon) {
            self.advance();
            Some(self.parse_type()?)
        } else {
            None
        };
        let end = annotation.as_ref().map_or(span, |ty| ty.span);
        Some(Param {
            name,
            annotation,
            span: span.merge(end),
        })
    }

    fn parse_if(&mut self) -> Option<Stmt> {
        let start = self.expect(TokenKind::If, "`if`")?;
        let condition = self.parse_expr()?;
        self.expect(TokenKind::Colon, "`:`")?;
        let then_body = self.parse_block()?;
        let mut elifs = Vec::new();
        while self.check(&TokenKind::Elif) {
            self.advance();
            let elif_cond = self.parse_expr()?;
            self.expect(TokenKind::Colon, "`:`")?;
            let elif_body = self.parse_block()?;
            elifs.push((elif_cond, elif_body));
        }
        let else_body = if self.check(&TokenKind::Else) {
            self.advance();
            self.expect(TokenKind::Colon, "`:`")?;
            self.parse_block()?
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
        self.expect(TokenKind::Colon, "`:`")?;
        let body = self.parse_block()?;
        let end = body.last().map_or(start, |stmt| stmt.span);
        Some(Stmt {
            kind: StmtKind::While { condition, body },
            span: start.merge(end),
        })
    }

    fn parse_for(&mut self) -> Option<Stmt> {
        let start = self.expect(TokenKind::For, "`for`")?;
        let (name, _) = self.expect_ident("loop variable")?;
        self.expect(TokenKind::In, "`in`")?;
        let iter = self.parse_expr()?;
        self.expect(TokenKind::Colon, "`:`")?;
        let body = self.parse_block()?;
        let end = body.last().map_or(start, |stmt| stmt.span);
        Some(Stmt {
            kind: StmtKind::For { name, iter, body },
            span: start.merge(end),
        })
    }

    fn parse_return(&mut self) -> Option<Stmt> {
        let start = self.expect(TokenKind::Return, "`return`")?;
        let value = if self.at_stmt_end() {
            None
        } else {
            Some(self.parse_expr()?)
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

    fn parse_simple_stmt(&mut self) -> Option<Stmt> {
        if let TokenKind::Ident(name) = self.current().kind.clone() {
            let name_span = self.current().span;
            if matches!(self.peek_kind(1), TokenKind::Colon | TokenKind::Eq) {
                self.advance();
                let annotation = if self.check(&TokenKind::Colon) {
                    self.advance();
                    Some(self.parse_type()?)
                } else {
                    None
                };
                self.expect(TokenKind::Eq, "`=`")?;
                let value = self.parse_expr()?;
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
        }
        let expr = self.parse_expr()?;
        if self.check(&TokenKind::Eq) {
            self.advance();
            let value = self.parse_expr()?;
            self.finish_stmt();
            return match expr.kind {
                ExprKind::Attr { target, name } => Some(Stmt {
                    span: expr.span.merge(value.span),
                    kind: StmtKind::AssignAttr {
                        target: *target,
                        name,
                        value,
                    },
                }),
                ExprKind::Index { target, index } => Some(Stmt {
                    span: expr.span.merge(value.span),
                    kind: StmtKind::AssignIndex {
                        target: *target,
                        index: *index,
                        value,
                    },
                }),
                _ => {
                    self.diagnostics.push(Diagnostic::error(
                        ErrorCode::InvalidAssignTarget,
                        "invalid assignment target",
                        expr.span,
                    ));
                    None
                }
            };
        }
        self.finish_stmt();
        Some(Stmt {
            span: expr.span,
            kind: StmtKind::Expr(expr),
        })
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
            if let Some(stmt) = self.parse_stmt() {
                body.push(stmt);
            } else {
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
        let (name, span) = self.expect_ident("type name")?;
        Some(TypeExpr { name, span })
    }

    fn parse_expr(&mut self) -> Option<Expr> {
        self.parse_or()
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
            let expr = self.parse_not()?;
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
        let mut left = self.parse_term()?;
        while let Some(op) = self.comparison_op() {
            self.advance();
            let right = self.parse_term()?;
            let span = left.span.merge(right.span);
            left = Expr {
                kind: ExprKind::Binary {
                    left: Box::new(left),
                    op,
                    right: Box::new(right),
                },
                span,
            };
        }
        Some(left)
    }

    fn parse_term(&mut self) -> Option<Expr> {
        let mut left = self.parse_factor()?;
        while let Some(op) = self.term_op() {
            self.advance();
            let right = self.parse_factor()?;
            let span = left.span.merge(right.span);
            left = Expr {
                kind: ExprKind::Binary {
                    left: Box::new(left),
                    op,
                    right: Box::new(right),
                },
                span,
            };
        }
        Some(left)
    }

    fn parse_factor(&mut self) -> Option<Expr> {
        let mut left = self.parse_unary()?;
        while let Some(op) = self.factor_op() {
            self.advance();
            let right = self.parse_unary()?;
            let span = left.span.merge(right.span);
            left = Expr {
                kind: ExprKind::Binary {
                    left: Box::new(left),
                    op,
                    right: Box::new(right),
                },
                span,
            };
        }
        Some(left)
    }

    fn parse_unary(&mut self) -> Option<Expr> {
        if self.check(&TokenKind::Await) {
            let token = self.advance();
            let expr = self.parse_unary()?;
            return Some(Expr {
                span: token.span.merge(expr.span),
                kind: ExprKind::Await(Box::new(expr)),
            });
        }
        if self.check(&TokenKind::Plus) || self.check(&TokenKind::Minus) {
            let token = self.advance();
            let op = if matches!(token.kind, TokenKind::Plus) {
                UnaryOp::Plus
            } else {
                UnaryOp::Minus
            };
            let expr = self.parse_unary()?;
            return Some(Expr {
                span: token.span.merge(expr.span),
                kind: ExprKind::Unary {
                    op,
                    expr: Box::new(expr),
                },
            });
        }
        self.parse_postfix()
    }

    fn parse_postfix(&mut self) -> Option<Expr> {
        let mut expr = self.parse_primary()?;
        loop {
            if self.check(&TokenKind::LParen) {
                self.advance();
                let mut args = Vec::new();
                if !self.check(&TokenKind::RParen) {
                    loop {
                        args.push(self.parse_expr()?);
                        if self.check(&TokenKind::Comma) {
                            self.advance();
                            if self.check(&TokenKind::RParen) {
                                break;
                            }
                            continue;
                        }
                        break;
                    }
                }
                let end = self.expect(TokenKind::RParen, "`)`")?;
                expr = Expr {
                    span: expr.span.merge(end),
                    kind: ExprKind::Call {
                        callee: Box::new(expr),
                        args,
                    },
                };
            } else if self.check(&TokenKind::LBracket) {
                self.advance();
                let index = self.parse_expr()?;
                let end = self.expect(TokenKind::RBracket, "`]`")?;
                expr = Expr {
                    span: expr.span.merge(end),
                    kind: ExprKind::Index {
                        target: Box::new(expr),
                        index: Box::new(index),
                    },
                };
            } else if self.check(&TokenKind::Dot) {
                self.advance();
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

    fn parse_primary(&mut self) -> Option<Expr> {
        let token = self.current().clone();
        match token.kind {
            TokenKind::Int(value) => {
                self.advance();
                Some(Expr {
                    kind: ExprKind::Int(value),
                    span: token.span,
                })
            }
            TokenKind::Float(value) => {
                self.advance();
                Some(Expr {
                    kind: ExprKind::Float(value),
                    span: token.span,
                })
            }
            TokenKind::String(value) => {
                self.advance();
                Some(Expr {
                    kind: ExprKind::String(value),
                    span: token.span,
                })
            }
            TokenKind::True => {
                self.advance();
                Some(Expr {
                    kind: ExprKind::Bool(true),
                    span: token.span,
                })
            }
            TokenKind::False => {
                self.advance();
                Some(Expr {
                    kind: ExprKind::Bool(false),
                    span: token.span,
                })
            }
            TokenKind::None => {
                self.advance();
                Some(Expr {
                    kind: ExprKind::None,
                    span: token.span,
                })
            }
            TokenKind::Ident(name) => {
                self.advance();
                Some(Expr {
                    kind: ExprKind::Name(name),
                    span: token.span,
                })
            }
            TokenKind::LParen => {
                self.advance();
                let expr = self.parse_expr()?;
                self.expect(TokenKind::RParen, "`)`")?;
                Some(expr)
            }
            TokenKind::LBracket => self.parse_list(),
            TokenKind::LBrace => self.parse_dict(),
            _ => {
                self.diagnostics.push(Diagnostic::error(
                    ErrorCode::UnexpectedToken,
                    format!("unexpected {}", token.kind.describe()),
                    token.span,
                ));
                None
            }
        }
    }

    fn parse_dict(&mut self) -> Option<Expr> {
        let start = self.expect(TokenKind::LBrace, "`{`")?;
        let mut pairs = Vec::new();
        if !self.check(&TokenKind::RBrace) {
            loop {
                let key = self.parse_expr()?;
                self.expect(TokenKind::Colon, "`:`")?;
                let value = self.parse_expr()?;
                pairs.push((key, value));
                if self.check(&TokenKind::Comma) {
                    self.advance();
                    if self.check(&TokenKind::RBrace) {
                        break;
                    }
                    continue;
                }
                break;
            }
        }
        let end = self.expect(TokenKind::RBrace, "`}`")?;
        Some(Expr {
            kind: ExprKind::Dict(pairs),
            span: start.merge(end),
        })
    }

    fn parse_list(&mut self) -> Option<Expr> {
        let start = self.expect(TokenKind::LBracket, "`[`")?;
        let mut items = Vec::new();
        if !self.check(&TokenKind::RBracket) {
            loop {
                items.push(self.parse_expr()?);
                if self.check(&TokenKind::Comma) {
                    self.advance();
                    if self.check(&TokenKind::RBracket) {
                        break;
                    }
                    continue;
                }
                break;
            }
        }
        let end = self.expect(TokenKind::RBracket, "`]`")?;
        Some(Expr {
            kind: ExprKind::List(items),
            span: start.merge(end),
        })
    }

    fn comparison_op(&self) -> Option<BinaryOp> {
        Some(match self.current().kind {
            TokenKind::EqEq => BinaryOp::Eq,
            TokenKind::BangEq => BinaryOp::NotEq,
            TokenKind::Lt => BinaryOp::Lt,
            TokenKind::LtEq => BinaryOp::LtEq,
            TokenKind::Gt => BinaryOp::Gt,
            TokenKind::GtEq => BinaryOp::GtEq,
            TokenKind::In => BinaryOp::In,
            _ => return None,
        })
    }

    fn term_op(&self) -> Option<BinaryOp> {
        Some(match self.current().kind {
            TokenKind::Plus => BinaryOp::Add,
            TokenKind::Minus => BinaryOp::Sub,
            _ => return None,
        })
    }

    fn factor_op(&self) -> Option<BinaryOp> {
        Some(match self.current().kind {
            TokenKind::Star => BinaryOp::Mul,
            TokenKind::Slash => BinaryOp::Div,
            TokenKind::SlashSlash => BinaryOp::FloorDiv,
            TokenKind::Percent => BinaryOp::Mod,
            _ => return None,
        })
    }

    fn finish_stmt(&mut self) {
        if self.check(&TokenKind::Newline) {
            self.advance();
        }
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
            TokenKind::Newline | TokenKind::Dedent | TokenKind::Eof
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
