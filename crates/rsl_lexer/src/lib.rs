//! Indentation-aware lexer for `RslPython`.

use rsl_diagnostics::{Diagnostic, DiagnosticBag, ErrorCode, Span};

/// Token kinds produced by the lexer.
#[derive(Clone, Debug, PartialEq)]
pub enum TokenKind {
    /// Identifier.
    Ident(String),
    /// Integer literal.
    Int(i64),
    /// Float literal.
    Float(f64),
    /// String literal.
    String(String),
    /// `class`
    Class,
    /// `def`
    Def,
    /// `return`
    Return,
    /// `if`
    If,
    /// `elif`
    Elif,
    /// `else`
    Else,
    /// `while`
    While,
    /// `for`
    For,
    /// `in`
    In,
    /// `and`
    And,
    /// `or`
    Or,
    /// `not`
    Not,
    /// `True`
    True,
    /// `False`
    False,
    /// `None`
    None,
    /// `pass`
    Pass,
    /// `break`
    Break,
    /// `continue`
    Continue,
    /// `const`
    Const,
    /// `try`
    Try,
    /// `except`
    Except,
    /// `finally`
    Finally,
    /// `raise`
    Raise,
    /// `import`
    Import,
    /// `from`
    From,
    /// `as`
    As,
    /// `async`
    Async,
    /// `await`
    Await,
    /// `+`
    Plus,
    /// `-`
    Minus,
    /// `*`
    Star,
    /// `/`
    Slash,
    /// `//`
    SlashSlash,
    /// `%`
    Percent,
    /// `=`
    Eq,
    /// `==`
    EqEq,
    /// `!=`
    BangEq,
    /// `<`
    Lt,
    /// `<=`
    LtEq,
    /// `>`
    Gt,
    /// `>=`
    GtEq,
    /// `(`
    LParen,
    /// `)`
    RParen,
    /// `[`
    LBracket,
    /// `]`
    RBracket,
    /// `{`
    LBrace,
    /// `}`
    RBrace,
    /// `,`
    Comma,
    /// `:`
    Colon,
    /// `.`
    Dot,
    /// `->`
    Arrow,
    /// End of a logical line.
    Newline,
    /// Increased indentation.
    Indent,
    /// Decreased indentation.
    Dedent,
    /// End of file.
    Eof,
}

impl TokenKind {
    /// Human-readable token name.
    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            Self::Ident(name) => format!("identifier `{name}`"),
            Self::Int(value) => format!("integer `{value}`"),
            Self::Float(value) => format!("float `{value}`"),
            Self::String(_) => "string".to_string(),
            Self::Class => "`class`".to_string(),
            Self::Def => "`def`".to_string(),
            Self::Return => "`return`".to_string(),
            Self::If => "`if`".to_string(),
            Self::Elif => "`elif`".to_string(),
            Self::Else => "`else`".to_string(),
            Self::While => "`while`".to_string(),
            Self::For => "`for`".to_string(),
            Self::In => "`in`".to_string(),
            Self::And => "`and`".to_string(),
            Self::Or => "`or`".to_string(),
            Self::Not => "`not`".to_string(),
            Self::True => "`True`".to_string(),
            Self::False => "`False`".to_string(),
            Self::None => "`None`".to_string(),
            Self::Pass => "`pass`".to_string(),
            Self::Break => "`break`".to_string(),
            Self::Continue => "`continue`".to_string(),
            Self::Const => "`const`".to_string(),
            Self::Try => "`try`".to_string(),
            Self::Except => "`except`".to_string(),
            Self::Finally => "`finally`".to_string(),
            Self::Raise => "`raise`".to_string(),
            Self::Import => "`import`".to_string(),
            Self::From => "`from`".to_string(),
            Self::As => "`as`".to_string(),
            Self::Async => "`async`".to_string(),
            Self::Await => "`await`".to_string(),
            Self::Plus => "`+`".to_string(),
            Self::Minus => "`-`".to_string(),
            Self::Star => "`*`".to_string(),
            Self::Slash => "`/`".to_string(),
            Self::SlashSlash => "`//`".to_string(),
            Self::Percent => "`%`".to_string(),
            Self::Eq => "`=`".to_string(),
            Self::EqEq => "`==`".to_string(),
            Self::BangEq => "`!=`".to_string(),
            Self::Lt => "`<`".to_string(),
            Self::LtEq => "`<=`".to_string(),
            Self::Gt => "`>`".to_string(),
            Self::GtEq => "`>=`".to_string(),
            Self::LParen => "`(`".to_string(),
            Self::RParen => "`)`".to_string(),
            Self::LBracket => "`[`".to_string(),
            Self::RBracket => "`]`".to_string(),
            Self::LBrace => "`{`".to_string(),
            Self::RBrace => "`}`".to_string(),
            Self::Comma => "`,`".to_string(),
            Self::Colon => "`:`".to_string(),
            Self::Dot => "`.`".to_string(),
            Self::Arrow => "`->`".to_string(),
            Self::Newline => "newline".to_string(),
            Self::Indent => "indent".to_string(),
            Self::Dedent => "dedent".to_string(),
            Self::Eof => "end of file".to_string(),
        }
    }
}

/// One lexed token.
#[derive(Clone, Debug, PartialEq)]
pub struct Token {
    /// Token kind.
    pub kind: TokenKind,
    /// Source span.
    pub span: Span,
}

/// Lexer output.
#[derive(Clone, Debug)]
pub struct LexOutput {
    /// Tokens, always ending with `Eof`.
    pub tokens: Vec<Token>,
    /// Diagnostics collected while lexing.
    pub diagnostics: DiagnosticBag,
}

/// Lexes a source string.
#[must_use]
pub fn lex(source: &str) -> LexOutput {
    Lexer::new(source).lex()
}

struct Lexer<'a> {
    source: &'a str,
    chars: Vec<(usize, char)>,
    index: usize,
    tokens: Vec<Token>,
    diagnostics: DiagnosticBag,
    indent_stack: Vec<usize>,
    at_line_start: bool,
    paren_depth: usize,
    pending_newline: bool,
}

impl<'a> Lexer<'a> {
    fn new(source: &'a str) -> Self {
        Self {
            source,
            chars: source.char_indices().collect(),
            index: 0,
            tokens: Vec::new(),
            diagnostics: DiagnosticBag::new(),
            indent_stack: vec![0],
            at_line_start: true,
            paren_depth: 0,
            pending_newline: false,
        }
    }

    fn lex(mut self) -> LexOutput {
        while !self.is_eof() {
            if self.at_line_start && self.paren_depth == 0 {
                self.handle_line_start();
                continue;
            }
            self.skip_inline_whitespace();
            if self.is_eof() {
                break;
            }
            let ch = self.peek_char();
            if ch == '\n' {
                self.bump();
                self.finish_line();
                continue;
            }
            if ch == '#' {
                self.skip_comment();
                continue;
            }
            self.lex_token();
        }
        self.finish_file();
        LexOutput {
            tokens: self.tokens,
            diagnostics: self.diagnostics,
        }
    }

    fn handle_line_start(&mut self) {
        let start = self.offset();
        let mut indent = 0;
        let mut saw_tab = false;
        let mut saw_space = false;
        while !self.is_eof() {
            match self.peek_char() {
                ' ' => {
                    saw_space = true;
                    indent += 1;
                    self.bump();
                }
                '\t' => {
                    saw_tab = true;
                    indent = (indent / 4 + 1) * 4;
                    self.bump();
                }
                '\n' => {
                    self.bump();
                    return;
                }
                '#' => {
                    self.skip_comment();
                    if !self.is_eof() && self.peek_char() == '\n' {
                        self.bump();
                    }
                    return;
                }
                _ => break,
            }
        }
        if saw_tab && saw_space {
            self.diagnostics.push(Diagnostic::error(
                ErrorCode::InvalidIndent,
                "mixed tabs and spaces in indentation",
                Span::new(start as u32, self.offset() as u32),
            ));
        }
        if self.is_eof() {
            return;
        }
        let current = *self.indent_stack.last().unwrap_or(&0);
        if indent > current {
            self.indent_stack.push(indent);
            self.push(TokenKind::Indent, start, self.offset());
        } else if indent < current {
            while indent < *self.indent_stack.last().unwrap_or(&0) {
                self.indent_stack.pop();
                self.push(TokenKind::Dedent, start, self.offset());
            }
            if indent != *self.indent_stack.last().unwrap_or(&0) {
                self.diagnostics.push(Diagnostic::error(
                    ErrorCode::InconsistentDedent,
                    "unindent does not match any outer indentation level",
                    Span::new(start as u32, self.offset() as u32),
                ));
            }
        }
        self.at_line_start = false;
    }

    fn finish_line(&mut self) {
        if self.paren_depth == 0 {
            if self.pending_newline {
                let offset = self.offset().saturating_sub(1);
                self.push(TokenKind::Newline, offset, self.offset());
            }
            self.pending_newline = false;
            self.at_line_start = true;
        }
    }

    fn finish_file(&mut self) {
        if self.pending_newline && self.paren_depth == 0 {
            let offset = self.source.len();
            self.push(TokenKind::Newline, offset, offset);
        }
        while self.indent_stack.len() > 1 {
            self.indent_stack.pop();
            let offset = self.source.len();
            self.push(TokenKind::Dedent, offset, offset);
        }
        let offset = self.source.len();
        self.push(TokenKind::Eof, offset, offset);
    }

    fn lex_token(&mut self) {
        let start = self.offset();
        let ch = self.bump();
        self.pending_newline = true;
        match ch {
            '(' => {
                self.paren_depth += 1;
                self.push(TokenKind::LParen, start, self.offset());
            }
            ')' => {
                self.paren_depth = self.paren_depth.saturating_sub(1);
                self.push(TokenKind::RParen, start, self.offset());
            }
            '[' => {
                self.paren_depth += 1;
                self.push(TokenKind::LBracket, start, self.offset());
            }
            ']' => {
                self.paren_depth = self.paren_depth.saturating_sub(1);
                self.push(TokenKind::RBracket, start, self.offset());
            }
            '{' => {
                self.paren_depth += 1;
                self.push(TokenKind::LBrace, start, self.offset());
            }
            '}' => {
                self.paren_depth = self.paren_depth.saturating_sub(1);
                self.push(TokenKind::RBrace, start, self.offset());
            }
            ',' => self.push(TokenKind::Comma, start, self.offset()),
            ':' => self.push(TokenKind::Colon, start, self.offset()),
            '.' => {
                if self.peek_char().is_ascii_digit() {
                    self.lex_float_from_dot(start);
                } else {
                    self.push(TokenKind::Dot, start, self.offset());
                }
            }
            '+' => self.push(TokenKind::Plus, start, self.offset()),
            '*' => self.push(TokenKind::Star, start, self.offset()),
            '%' => self.push(TokenKind::Percent, start, self.offset()),
            '/' => {
                if self.peek_char() == '/' {
                    self.bump();
                    self.push(TokenKind::SlashSlash, start, self.offset());
                } else {
                    self.push(TokenKind::Slash, start, self.offset());
                }
            }
            '=' => {
                if self.peek_char() == '=' {
                    self.bump();
                    self.push(TokenKind::EqEq, start, self.offset());
                } else {
                    self.push(TokenKind::Eq, start, self.offset());
                }
            }
            '!' => {
                if self.peek_char() == '=' {
                    self.bump();
                    self.push(TokenKind::BangEq, start, self.offset());
                } else {
                    self.error_char(start, ch);
                }
            }
            '<' => {
                if self.peek_char() == '=' {
                    self.bump();
                    self.push(TokenKind::LtEq, start, self.offset());
                } else {
                    self.push(TokenKind::Lt, start, self.offset());
                }
            }
            '>' => {
                if self.peek_char() == '=' {
                    self.bump();
                    self.push(TokenKind::GtEq, start, self.offset());
                } else {
                    self.push(TokenKind::Gt, start, self.offset());
                }
            }
            '-' => {
                if self.peek_char() == '>' {
                    self.bump();
                    self.push(TokenKind::Arrow, start, self.offset());
                } else {
                    self.push(TokenKind::Minus, start, self.offset());
                }
            }
            '"' | '\'' => self.lex_string(start, ch),
            ch if ch.is_ascii_digit() => self.lex_number(start),
            ch if is_ident_start(ch) => self.lex_ident(start),
            _ => self.error_char(start, ch),
        }
    }

    fn lex_ident(&mut self, start: usize) {
        while is_ident_continue(self.peek_char()) {
            self.bump();
        }
        let text = &self.source[start..self.offset()];
        let kind = match text {
            "class" => TokenKind::Class,
            "def" => TokenKind::Def,
            "return" => TokenKind::Return,
            "if" => TokenKind::If,
            "elif" => TokenKind::Elif,
            "else" => TokenKind::Else,
            "while" => TokenKind::While,
            "for" => TokenKind::For,
            "in" => TokenKind::In,
            "and" => TokenKind::And,
            "or" => TokenKind::Or,
            "not" => TokenKind::Not,
            "True" => TokenKind::True,
            "False" => TokenKind::False,
            "None" => TokenKind::None,
            "pass" => TokenKind::Pass,
            "break" => TokenKind::Break,
            "continue" => TokenKind::Continue,
            "const" => TokenKind::Const,
            "try" => TokenKind::Try,
            "except" => TokenKind::Except,
            "finally" => TokenKind::Finally,
            "raise" => TokenKind::Raise,
            "import" => TokenKind::Import,
            "from" => TokenKind::From,
            "as" => TokenKind::As,
            "async" => TokenKind::Async,
            "await" => TokenKind::Await,
            _ => TokenKind::Ident(text.to_string()),
        };
        self.push(kind, start, self.offset());
    }

    fn lex_number(&mut self, start: usize) {
        while self.peek_char().is_ascii_digit() {
            self.bump();
        }
        if self.peek_char() == '.' && self.peek_next().is_ascii_digit() {
            self.bump();
            while self.peek_char().is_ascii_digit() {
                self.bump();
            }
            self.push_float(start);
        } else {
            let text = &self.source[start..self.offset()];
            match text.parse::<i64>() {
                Ok(value) => self.push(TokenKind::Int(value), start, self.offset()),
                Err(_) => self.diagnostics.push(Diagnostic::error(
                    ErrorCode::UnexpectedChar,
                    "integer literal is out of range",
                    Span::new(start as u32, self.offset() as u32),
                )),
            }
        }
    }

    fn lex_float_from_dot(&mut self, start: usize) {
        while self.peek_char().is_ascii_digit() {
            self.bump();
        }
        self.push_float(start);
    }

    fn push_float(&mut self, start: usize) {
        let text = &self.source[start..self.offset()];
        match text.parse::<f64>() {
            Ok(value) => self.push(TokenKind::Float(value), start, self.offset()),
            Err(_) => self.diagnostics.push(Diagnostic::error(
                ErrorCode::UnexpectedChar,
                "invalid float literal",
                Span::new(start as u32, self.offset() as u32),
            )),
        }
    }

    fn lex_string(&mut self, start: usize, quote: char) {
        let mut value = String::new();
        while !self.is_eof() {
            let ch = self.bump();
            if ch == quote {
                self.push(TokenKind::String(value), start, self.offset());
                return;
            }
            if ch == '\n' {
                break;
            }
            if ch == '\\' {
                if self.is_eof() {
                    break;
                }
                let escaped = self.bump();
                value.push(match escaped {
                    'n' => '\n',
                    't' => '\t',
                    'r' => '\r',
                    '\\' => '\\',
                    '\'' => '\'',
                    '"' => '"',
                    other => other,
                });
            } else {
                value.push(ch);
            }
        }
        self.diagnostics.push(Diagnostic::error(
            ErrorCode::UnterminatedString,
            "unterminated string literal",
            Span::new(start as u32, self.offset() as u32),
        ));
    }

    fn skip_inline_whitespace(&mut self) {
        while matches!(self.peek_char(), ' ' | '\t' | '\r') {
            self.bump();
        }
    }

    fn skip_comment(&mut self) {
        while !self.is_eof() && self.peek_char() != '\n' {
            self.bump();
        }
    }

    fn error_char(&mut self, start: usize, ch: char) {
        self.diagnostics.push(Diagnostic::error(
            ErrorCode::UnexpectedChar,
            format!("unexpected character `{ch}`"),
            Span::new(start as u32, self.offset() as u32),
        ));
    }

    fn push(&mut self, kind: TokenKind, start: usize, end: usize) {
        self.tokens.push(Token {
            kind,
            span: Span::new(start as u32, end as u32),
        });
    }

    fn peek_char(&self) -> char {
        self.chars.get(self.index).map_or('\0', |(_, ch)| *ch)
    }

    fn peek_next(&self) -> char {
        self.chars.get(self.index + 1).map_or('\0', |(_, ch)| *ch)
    }

    fn bump(&mut self) -> char {
        let ch = self.peek_char();
        if !self.is_eof() {
            self.index += 1;
        }
        ch
    }

    fn offset(&self) -> usize {
        self.chars
            .get(self.index)
            .map_or(self.source.len(), |(offset, _)| *offset)
    }

    const fn is_eof(&self) -> bool {
        self.index >= self.chars.len()
    }
}

const fn is_ident_start(ch: char) -> bool {
    ch == '_' || ch.is_ascii_alphabetic()
}

const fn is_ident_continue(ch: char) -> bool {
    ch == '_' || ch.is_ascii_alphanumeric()
}

/// Formats tokens for snapshot tests.
#[must_use]
pub fn dump_tokens(tokens: &[Token]) -> String {
    tokens
        .iter()
        .map(|token| {
            format!(
                "{:?} @ {}..{}",
                token.kind, token.span.start, token.span.end
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use rsl_diagnostics::{SourceFile, render_diagnostics_plain};

    #[test]
    fn lexes_function_and_indent() {
        let source = "def add(a: int, b: int) -> int:\n    return a + b\n";
        let output = lex(source);
        assert!(!output.diagnostics.has_errors());
        insta::assert_snapshot!(dump_tokens(&output.tokens));
    }

    #[test]
    fn reports_unterminated_string() {
        let source = "x = \"hello\n";
        let output = lex(source);
        assert!(output.diagnostics.has_errors());
        let file = SourceFile::new("bad.rspy", source);
        insta::assert_snapshot!(render_diagnostics_plain(
            &file,
            output.diagnostics.diagnostics()
        ));
    }
}
