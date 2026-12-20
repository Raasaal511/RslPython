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
    /// Integer literal outside the 64-bit range, as decimal text.
    BigInt(String),
    /// String literal.
    String(String),
    /// Bytes literal.
    Bytes(Vec<u8>),
    /// f-string literal.
    Format(Vec<FormatToken>),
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
    /// `with`
    With,
    /// `is`
    Is,
    /// `lambda`
    Lambda,
    /// `global`
    Global,
    /// `nonlocal`
    Nonlocal,
    /// `del`
    Del,
    /// `assert`
    Assert,
    /// `yield`, reserved for generators.
    Yield,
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
    /// `**`
    StarStar,
    /// `&`
    Amp,
    /// `|`
    Pipe,
    /// `^`
    Caret,
    /// `~`
    Tilde,
    /// `<<`
    LtLt,
    /// `>>`
    GtGt,
    /// `@`
    At,
    /// Augmented assignment such as `+=`, holding the operator text.
    OpEq(&'static str),
    /// `;`
    Semicolon,
    /// End of a logical line.
    Newline,
    /// Increased indentation.
    Indent,
    /// Decreased indentation.
    Dedent,
    /// End of file.
    Eof,
}

/// Piece of an f-string literal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FormatToken {
    /// Literal text.
    Text(String),
    /// Interpolated expression.
    Value {
        /// Expression source.
        source: String,
        /// Byte offset of the expression in the file.
        offset: u32,
        /// `!r` was used.
        repr: bool,
        /// Text after `:`.
        spec: String,
    },
}

impl TokenKind {
    /// Human-readable token name.
    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            Self::Ident(name) => format!("identifier `{name}`"),
            Self::Int(value) => format!("integer `{value}`"),
            Self::Float(value) => format!("float `{value}`"),
            Self::BigInt(value) => format!("integer `{value}`"),
            Self::String(_) => "string".to_string(),
            Self::Bytes(_) => "bytes".to_string(),
            Self::Format(_) => "f-string".to_string(),
            Self::With => "`with`".to_string(),
            Self::Is => "`is`".to_string(),
            Self::Lambda => "`lambda`".to_string(),
            Self::Global => "`global`".to_string(),
            Self::Nonlocal => "`nonlocal`".to_string(),
            Self::Del => "`del`".to_string(),
            Self::Assert => "`assert`".to_string(),
            Self::Yield => "`yield`".to_string(),
            Self::StarStar => "`**`".to_string(),
            Self::Amp => "`&`".to_string(),
            Self::Pipe => "`|`".to_string(),
            Self::Caret => "`^`".to_string(),
            Self::Tilde => "`~`".to_string(),
            Self::LtLt => "`<<`".to_string(),
            Self::GtGt => "`>>`".to_string(),
            Self::At => "`@`".to_string(),
            Self::OpEq(op) => format!("`{op}=`"),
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
            Self::Semicolon => "`;`".to_string(),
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

/// Lexes an expression embedded at `offset` in a larger file.
#[must_use]
pub fn lex_expression(source: &str, offset: u32) -> LexOutput {
    let mut lexer = Lexer::new(source);
    lexer.at_line_start = false;
    lexer.paren_depth = 1;
    let mut output = lexer.lex();
    for token in &mut output.tokens {
        token.span = shift(token.span, offset);
    }
    let mut diagnostics = DiagnosticBag::new();
    for mut diagnostic in output.diagnostics.into_diagnostics() {
        diagnostic.span = shift(diagnostic.span, offset);
        diagnostics.push(diagnostic);
    }
    output.diagnostics = diagnostics;
    output
}

const fn shift(span: Span, offset: u32) -> Span {
    Span::new(span.start + offset, span.end + offset)
}

/// Lexes a source string.
#[must_use]
pub fn lex(source: &str) -> LexOutput {
    Lexer::new(source).lex()
}

#[derive(Clone, Copy, Default)]
struct StringPrefix {
    raw: bool,
    format: bool,
    bytes: bool,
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
            if ch == '\\' && matches!(self.peek_next(), '\n' | '\r') {
                self.bump();
                while matches!(self.peek_char(), '\r') {
                    self.bump();
                }
                self.bump();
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
                '\r' => {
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
            ';' => self.push(TokenKind::Semicolon, start, self.offset()),
            ':' => self.push(TokenKind::Colon, start, self.offset()),
            '.' => {
                if self.peek_char().is_ascii_digit() {
                    self.lex_float_from_dot(start);
                } else {
                    self.push(TokenKind::Dot, start, self.offset());
                }
            }
            '+' => self.lex_operator(start, TokenKind::Plus, "+"),
            '%' => self.lex_operator(start, TokenKind::Percent, "%"),
            '&' => self.lex_operator(start, TokenKind::Amp, "&"),
            '|' => self.lex_operator(start, TokenKind::Pipe, "|"),
            '^' => self.lex_operator(start, TokenKind::Caret, "^"),
            '~' => self.push(TokenKind::Tilde, start, self.offset()),
            '@' => self.push(TokenKind::At, start, self.offset()),
            '*' => {
                if self.eat('*') {
                    self.lex_operator(start, TokenKind::StarStar, "**");
                } else {
                    self.lex_operator(start, TokenKind::Star, "*");
                }
            }
            '/' => {
                if self.eat('/') {
                    self.lex_operator(start, TokenKind::SlashSlash, "//");
                } else {
                    self.lex_operator(start, TokenKind::Slash, "/");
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
                } else if self.eat('<') {
                    self.lex_operator(start, TokenKind::LtLt, "<<");
                } else {
                    self.push(TokenKind::Lt, start, self.offset());
                }
            }
            '>' => {
                if self.peek_char() == '=' {
                    self.bump();
                    self.push(TokenKind::GtEq, start, self.offset());
                } else if self.eat('>') {
                    self.lex_operator(start, TokenKind::GtGt, ">>");
                } else {
                    self.push(TokenKind::Gt, start, self.offset());
                }
            }
            '-' => {
                if self.peek_char() == '>' {
                    self.bump();
                    self.push(TokenKind::Arrow, start, self.offset());
                } else {
                    self.lex_operator(start, TokenKind::Minus, "-");
                }
            }
            '"' | '\'' => self.lex_string(start, ch, StringPrefix::default()),
            'r' | 'R' | 'f' | 'F' | 'b' | 'B' if self.string_prefix(ch).is_some() => {
                let prefix = self.string_prefix(ch).unwrap_or_default();
                let mut quote = self.bump();
                // The second letter of `rf` or `rb`.
                if quote.is_alphabetic() {
                    quote = self.bump();
                }
                self.lex_string(start, quote, prefix);
            }
            ch if ch.is_ascii_digit() => self.lex_number(start),
            ch if is_ident_start(ch) => self.lex_ident(start),
            _ => self.error_char(start, ch),
        }
    }

    fn eat(&mut self, expected: char) -> bool {
        if self.peek_char() == expected {
            self.bump();
            return true;
        }
        false
    }

    /// Pushes an operator, or its augmented form when `=` follows.
    fn lex_operator(&mut self, start: usize, kind: TokenKind, text: &'static str) {
        if self.eat('=') {
            self.push(TokenKind::OpEq(text), start, self.offset());
        } else {
            self.push(kind, start, self.offset());
        }
    }

    fn string_prefix(&self, first: char) -> Option<StringPrefix> {
        let first = first.to_ascii_lowercase();
        let next = self.peek_char().to_ascii_lowercase();
        let both = matches!((first, next), ('r', 'f' | 'b') | ('f' | 'b', 'r'));
        let quote = if both { self.peek_next() } else { next };
        let has = |letter| first == letter || both && next == letter;
        matches!(quote, '"' | '\'').then_some(StringPrefix {
            raw: has('r'),
            format: has('f'),
            bytes: has('b'),
        })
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
            "with" => TokenKind::With,
            "is" => TokenKind::Is,
            "lambda" => TokenKind::Lambda,
            "global" => TokenKind::Global,
            "nonlocal" => TokenKind::Nonlocal,
            "del" => TokenKind::Del,
            "assert" => TokenKind::Assert,
            "yield" => TokenKind::Yield,
            _ => TokenKind::Ident(text.to_string()),
        };
        self.push(kind, start, self.offset());
    }

    fn lex_number(&mut self, start: usize) {
        if self.source[start..].starts_with('0')
            && matches!(self.peek_char(), 'x' | 'X' | 'o' | 'O' | 'b' | 'B')
        {
            let radix = match self.bump() {
                'x' | 'X' => 16,
                'o' | 'O' => 8,
                _ => 2,
            };
            let digits = self.offset();
            while self.peek_char().is_ascii_alphanumeric() || self.peek_char() == '_' {
                self.bump();
            }
            let text = self.source[digits..self.offset()].replace('_', "");
            match i64::from_str_radix(&text, radix) {
                Ok(value) => self.push(TokenKind::Int(value), start, self.offset()),
                Err(_) => self.number_error(start, "invalid integer literal"),
            }
            return;
        }
        self.skip_digits();
        let mut float = false;
        if self.peek_char() == '.' && !is_ident_start(self.peek_next()) && self.peek_next() != '.' {
            float = true;
            self.bump();
            self.skip_digits();
        }
        if self.skip_exponent() || float {
            self.push_float(start);
            return;
        }
        let text = self.source[start..self.offset()].replace('_', "");
        let kind = text
            .parse::<i64>()
            .map_or_else(|_| TokenKind::BigInt(text), TokenKind::Int);
        self.push(kind, start, self.offset());
    }

    fn skip_digits(&mut self) {
        while self.peek_char().is_ascii_digit() || self.peek_char() == '_' {
            self.bump();
        }
    }

    fn skip_exponent(&mut self) -> bool {
        if !matches!(self.peek_char(), 'e' | 'E') {
            return false;
        }
        let sign = matches!(self.peek_next(), '+' | '-');
        let digit = self
            .chars
            .get(self.index + 1 + usize::from(sign))
            .is_some_and(|(_, ch)| ch.is_ascii_digit());
        if digit {
            self.bump();
            if sign {
                self.bump();
            }
            self.skip_digits();
        }
        digit
    }

    fn number_error(&mut self, start: usize, message: &str) {
        self.diagnostics.push(Diagnostic::error(
            ErrorCode::UnexpectedChar,
            message,
            Span::new(start as u32, self.offset() as u32),
        ));
    }

    fn lex_float_from_dot(&mut self, start: usize) {
        self.skip_digits();
        self.skip_exponent();
        self.push_float(start);
    }

    fn push_float(&mut self, start: usize) {
        let text = self.source[start..self.offset()].replace('_', "");
        match text.parse::<f64>() {
            Ok(value) => self.push(TokenKind::Float(value), start, self.offset()),
            Err(_) => self.number_error(start, "invalid float literal"),
        }
    }

    fn lex_string(&mut self, start: usize, quote: char, prefix: StringPrefix) {
        let triple = self.peek_char() == quote && self.peek_next() == quote;
        if triple {
            self.bump();
            self.bump();
        }
        let mut parts = Vec::new();
        let mut value = String::new();
        while !self.is_eof() {
            let ch = self.bump();
            if ch == quote && !triple {
                return self.push_string(start, value, parts, prefix);
            }
            if ch == quote && self.peek_char() == quote && self.peek_next() == quote {
                self.bump();
                self.bump();
                return self.push_string(start, value, parts, prefix);
            }
            match ch {
                '\n' if !triple => break,
                '\\' if prefix.raw => {
                    value.push(ch);
                    if !self.is_eof() && (triple || self.peek_char() != '\n') {
                        value.push(self.bump());
                    }
                }
                '\\' => self.lex_escape(&mut value, prefix.bytes),
                '{' if prefix.format && !self.eat('{') => {
                    if !value.is_empty() {
                        parts.push(FormatToken::Text(std::mem::take(&mut value)));
                    }
                    let Some(part) = self.lex_format_value(quote, triple) else {
                        self.diagnostics.push(Diagnostic::error(
                            ErrorCode::UnterminatedString,
                            "invalid expression in f-string",
                            Span::new(start as u32, self.offset() as u32),
                        ));
                        return self.push_string(start, value, parts, prefix);
                    };
                    parts.push(part);
                }
                '}' if prefix.format => {
                    self.eat('}');
                    value.push('}');
                }
                _ => value.push(ch),
            }
        }
        self.diagnostics.push(Diagnostic::error(
            ErrorCode::UnterminatedString,
            "unterminated string literal",
            Span::new(start as u32, self.offset() as u32),
        ));
    }

    fn push_string(
        &mut self,
        start: usize,
        value: String,
        mut parts: Vec<FormatToken>,
        prefix: StringPrefix,
    ) {
        let kind = if prefix.format {
            if !value.is_empty() {
                parts.push(FormatToken::Text(value));
            }
            TokenKind::Format(parts)
        } else if prefix.bytes {
            // Escapes such as `\xff` were read as the character with the same code.
            let bytes = value.chars().map(|ch| u8::try_from(ch).unwrap_or(b'?'));
            if !self.source[start..self.offset()].is_ascii() {
                self.diagnostics.push(Diagnostic::error(
                    ErrorCode::UnexpectedChar,
                    "bytes can only contain ASCII characters; write `\"...\".encode()` for other text",
                    Span::new(start as u32, self.offset() as u32),
                ));
            }
            TokenKind::Bytes(bytes.collect())
        } else {
            TokenKind::String(value)
        };
        self.push(kind, start, self.offset());
    }

    fn lex_escape(&mut self, value: &mut String, bytes: bool) {
        if self.is_eof() {
            return;
        }
        let start = self.offset();
        let escaped = self.bump();
        let digits = match escaped {
            'n' => return value.push('\n'),
            't' => return value.push('\t'),
            'r' => return value.push('\r'),
            '0' => return value.push('\0'),
            '\n' => return,
            '\\' | '\'' | '"' => return value.push(escaped),
            'x' => 2,
            'u' if !bytes => 4,
            'U' if !bytes => 8,
            other => {
                value.push('\\');
                return value.push(other);
            }
        };
        let mut code = 0_u32;
        for _ in 0..digits {
            let Some(digit) = self.peek_char().to_digit(16) else {
                return self.number_error(start, "invalid escape sequence");
            };
            self.bump();
            code = code.wrapping_mul(16).wrapping_add(digit);
        }
        match char::from_u32(code) {
            Some(ch) => value.push(ch),
            None => self.number_error(start, "invalid escape sequence"),
        }
    }

    /// Reads `expr`, `!r`, and `:spec` up to the closing brace.
    fn lex_format_value(&mut self, quote: char, triple: bool) -> Option<FormatToken> {
        let start = self.offset();
        let mut depth = 0_usize;
        let mut inner: Option<char> = None;
        loop {
            if self.is_eof() || (self.peek_char() == '\n' && !triple) {
                return None;
            }
            let ch = self.peek_char();
            if let Some(open) = inner {
                if ch == open {
                    inner = None;
                }
                self.bump();
                continue;
            }
            match ch {
                _ if ch == quote && !triple => return None,
                '"' | '\'' => inner = Some(ch),
                '(' | '[' | '{' => depth += 1,
                ')' | ']' => depth = depth.saturating_sub(1),
                '}' | ':' if depth == 0 => break,
                '!' if depth == 0 && self.peek_next() != '=' => break,
                '}' => depth -= 1,
                _ => {}
            }
            self.bump();
        }
        let source = self.source[start..self.offset()].to_string();
        let mut repr = false;
        if self.eat('!') {
            match self.bump() {
                'r' => repr = true,
                's' => {}
                _ => return None,
            }
        }
        let mut spec = String::new();
        if self.eat(':') {
            while !self.is_eof() && self.peek_char() != '}' {
                let ch = self.bump();
                if ch == '{' || ch == quote || ch == '\n' {
                    return None;
                }
                spec.push(ch);
            }
        }
        if !self.eat('}') || source.trim().is_empty() {
            return None;
        }
        Some(FormatToken::Value {
            source,
            offset: start as u32,
            repr,
            spec,
        })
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

fn is_ident_start(ch: char) -> bool {
    ch == '_' || ch.is_alphabetic()
}

fn is_ident_continue(ch: char) -> bool {
    ch == '_' || ch.is_alphanumeric()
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
