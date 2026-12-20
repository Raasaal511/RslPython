//! Spans, diagnostic codes, and pretty error rendering.

use std::fmt::Write as _;
use std::ops::Range;
use std::path::Path;

use ariadne::{Color, Config, IndexType, Label, Report, ReportKind, Source};

/// Byte span in a source file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Span {
    /// Inclusive start byte offset.
    pub start: u32,
    /// Exclusive end byte offset.
    pub end: u32,
}

impl Span {
    /// Creates a span from byte offsets.
    #[must_use]
    pub const fn new(start: u32, end: u32) -> Self {
        Self { start, end }
    }

    /// Creates a span covering a single byte.
    #[must_use]
    pub const fn point(offset: u32) -> Self {
        Self {
            start: offset,
            end: offset.saturating_add(1),
        }
    }

    /// Merges two spans into one covering both.
    #[must_use]
    pub fn merge(self, other: Self) -> Self {
        Self {
            start: self.start.min(other.start),
            end: self.end.max(other.end),
        }
    }

    /// Returns the span as a `usize` range.
    #[must_use]
    pub const fn range(self) -> Range<usize> {
        self.start as usize..self.end as usize
    }
}

/// Named source text used by diagnostics.
#[derive(Clone, Debug)]
pub struct SourceFile {
    /// Display name, usually a path.
    pub name: String,
    /// Full source text.
    pub source: String,
}

impl SourceFile {
    /// Creates a source file.
    #[must_use]
    pub fn new(name: impl Into<String>, source: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            source: source.into(),
        }
    }

    /// Reads a source file from disk, see [`clean_source`].
    ///
    /// # Errors
    ///
    /// Returns an error when the file cannot be read or is not UTF-8.
    pub fn read(path: &Path) -> std::io::Result<Self> {
        let source = clean_source(&std::fs::read_to_string(path)?);
        Ok(Self::new(path.display().to_string(), source))
    }
}

/// Removes a byte order mark and turns every line ending into `\n`, as `CPython` does.
///
/// Windows editors write both, and neither may change what a program means.
#[must_use]
pub fn clean_source(text: &str) -> String {
    text.strip_prefix('\u{feff}')
        .unwrap_or(text)
        .replace("\r\n", "\n")
        .replace('\r', "\n")
}

/// Diagnostic severity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    /// Hard error.
    Error,
    /// Warning.
    Warning,
}

/// Stable diagnostic code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorCode {
    /// Unexpected character.
    UnexpectedChar,
    /// Unterminated string.
    UnterminatedString,
    /// Invalid indentation.
    InvalidIndent,
    /// Inconsistent dedent.
    InconsistentDedent,
    /// Unexpected token.
    UnexpectedToken,
    /// Expected a specific token.
    ExpectedToken,
    /// Invalid assignment target.
    InvalidAssignTarget,
    /// Unknown type name.
    UnknownType,
    /// Annotated assignment mismatch.
    AssignMismatch,
    /// Argument type mismatch.
    ArgMismatch,
    /// Return type mismatch.
    ReturnMismatch,
    /// Annotated name rebound with another type.
    RebindMismatch,
    /// Value that may be `None` used without a check.
    MaybeNone,
    /// Field or method that the type does not have.
    UnknownAttribute,
    /// Missing, extra, or unknown argument.
    ArgCount,
    /// Undefined name.
    UndefinedName,
    /// Runtime type error.
    TypeError,
    /// Division by zero.
    DivisionByZero,
    /// Index out of range.
    IndexOutOfRange,
    /// Arity mismatch.
    ArityMismatch,
    /// Annotated runtime mismatch.
    RuntimeAnnotMismatch,
    /// Reassignment of a constant.
    ConstReassign,
    /// Import failure.
    ImportError,
    /// Uncaught exception.
    UncaughtException,
    /// HTTP client failure.
    HttpError,
}

impl ErrorCode {
    /// Returns the public code string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UnexpectedChar => "E0001",
            Self::UnterminatedString => "E0002",
            Self::InvalidIndent => "E0003",
            Self::InconsistentDedent => "E0004",
            Self::UnexpectedToken => "E0101",
            Self::ExpectedToken => "E0102",
            Self::InvalidAssignTarget => "E0103",
            Self::UnknownType => "E0201",
            Self::AssignMismatch => "E0202",
            Self::ArgMismatch => "E0203",
            Self::ReturnMismatch => "E0204",
            Self::RebindMismatch => "E0205",
            Self::MaybeNone => "E0207",
            Self::UnknownAttribute => "E0208",
            Self::ArgCount => "E0209",
            Self::UndefinedName => "E0301",
            Self::TypeError => "E0302",
            Self::DivisionByZero => "E0303",
            Self::IndexOutOfRange => "E0304",
            Self::ArityMismatch => "E0305",
            Self::RuntimeAnnotMismatch => "E0306",
            Self::ConstReassign => "E0206",
            Self::ImportError => "E0307",
            Self::UncaughtException => "E0308",
            Self::HttpError => "E0309",
        }
    }
}

/// Secondary label attached to a diagnostic.
#[derive(Clone, Debug)]
pub struct LabelNote {
    /// Label span.
    pub span: Span,
    /// Label text.
    pub message: String,
}

/// One compiler or runtime diagnostic.
#[derive(Clone, Debug)]
pub struct Diagnostic {
    /// Severity.
    pub severity: Severity,
    /// Stable code.
    pub code: ErrorCode,
    /// Primary message.
    pub message: String,
    /// Primary span.
    pub span: Span,
    /// Extra labels.
    pub labels: Vec<LabelNote>,
    /// Trailing notes.
    pub notes: Vec<String>,
}

impl Diagnostic {
    /// Creates an error diagnostic.
    #[must_use]
    pub fn error(code: ErrorCode, message: impl Into<String>, span: Span) -> Self {
        Self {
            severity: Severity::Error,
            code,
            message: message.into(),
            span,
            labels: Vec::new(),
            notes: Vec::new(),
        }
    }

    /// Adds a secondary label.
    #[must_use]
    pub fn with_label(mut self, span: Span, message: impl Into<String>) -> Self {
        self.labels.push(LabelNote {
            span,
            message: message.into(),
        });
        self
    }

    /// Adds a note.
    #[must_use]
    pub fn with_note(mut self, note: impl Into<String>) -> Self {
        self.notes.push(note.into());
        self
    }
}

/// Collection of diagnostics plus the source they refer to.
#[derive(Clone, Debug, Default)]
pub struct DiagnosticBag {
    diagnostics: Vec<Diagnostic>,
}

impl DiagnosticBag {
    /// Creates an empty bag.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Pushes a diagnostic.
    pub fn push(&mut self, diagnostic: Diagnostic) {
        self.diagnostics.push(diagnostic);
    }

    /// Returns true if any error is present.
    #[must_use]
    pub fn has_errors(&self) -> bool {
        self.diagnostics
            .iter()
            .any(|diagnostic| diagnostic.severity == Severity::Error)
    }

    /// Returns the stored diagnostics.
    #[must_use]
    pub fn diagnostics(&self) -> &[Diagnostic] {
        &self.diagnostics
    }

    /// Consumes the bag and returns the diagnostics.
    #[must_use]
    pub fn into_diagnostics(self) -> Vec<Diagnostic> {
        self.diagnostics
    }
}

/// Renders diagnostics to a colored string.
#[must_use]
pub fn render_diagnostics(file: &SourceFile, diagnostics: &[Diagnostic]) -> String {
    let mut output = Vec::new();
    for diagnostic in diagnostics {
        let kind = match diagnostic.severity {
            Severity::Error => ReportKind::Error,
            Severity::Warning => ReportKind::Warning,
        };
        let mut builder = Report::build(kind, (file.name.as_str(), diagnostic.span.range()))
            // Spans count bytes, which differ from characters in non-ASCII source.
            .with_config(Config::default().with_index_type(IndexType::Byte))
            .with_code(diagnostic.code.as_str())
            .with_message(&diagnostic.message)
            .with_label(
                Label::new((file.name.as_str(), diagnostic.span.range()))
                    .with_message(&diagnostic.message)
                    .with_color(Color::Red),
            );
        for label in &diagnostic.labels {
            builder = builder.with_label(
                Label::new((file.name.as_str(), label.span.range()))
                    .with_message(&label.message)
                    .with_color(Color::Yellow),
            );
        }
        for note in &diagnostic.notes {
            builder = builder.with_note(note);
        }
        let report = builder.finish();
        let _ = report.write(
            (file.name.as_str(), Source::from(file.source.as_str())),
            &mut output,
        );
    }
    String::from_utf8_lossy(&output).into_owned()
}

/// Renders diagnostics without ANSI colors, useful for tests.
#[must_use]
pub fn render_diagnostics_plain(file: &SourceFile, diagnostics: &[Diagnostic]) -> String {
    let rendered = render_diagnostics(file, diagnostics);
    strip_ansi(&rendered)
}

/// Prints diagnostics to standard error, with colors only when a person is watching.
pub fn print_diagnostics(file: &SourceFile, diagnostics: &[Diagnostic]) {
    // This stream removes colors outside a terminal and turns them on in an old Windows console.
    anstream::eprint!("{}", render_diagnostics(file, diagnostics));
}

fn strip_ansi(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\u{1b}' && chars.peek() == Some(&'[') {
            chars.next();
            for next in chars.by_ref() {
                if next.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            output.push(ch);
        }
    }
    output
}

/// Formats a compact one-line summary, used by the REPL.
#[must_use]
pub fn summarize(diagnostics: &[Diagnostic]) -> String {
    let mut output = String::new();
    for diagnostic in diagnostics {
        let _ = writeln!(
            output,
            "{}: {}",
            diagnostic.code.as_str(),
            diagnostic.message
        );
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_are_stable() {
        assert_eq!(ErrorCode::UnexpectedChar.as_str(), "E0001");
        assert_eq!(ErrorCode::ReturnMismatch.as_str(), "E0204");
        assert_eq!(ErrorCode::RuntimeAnnotMismatch.as_str(), "E0306");
    }

    #[test]
    fn cleans_windows_files() {
        assert_eq!(clean_source("\u{feff}a\r\nb\rc\n"), "a\nb\nc\n");
    }

    #[test]
    fn spans_count_bytes() {
        let source = "s = \"Привет\"\nbad\n";
        let start = u32::try_from(source.find("bad").unwrap_or(0)).unwrap_or(0);
        let diagnostic = Diagnostic::error(
            ErrorCode::UndefinedName,
            "here",
            Span::new(start, start + 3),
        );
        let rendered =
            render_diagnostics_plain(&SourceFile::new("demo.rspy", source), &[diagnostic]);
        assert!(rendered.contains("demo.rspy:2:1"), "{rendered}");
    }

    #[test]
    fn render_mentions_code_and_message() {
        let file = SourceFile::new("demo.rspy", "x = @\n");
        let diagnostic = Diagnostic::error(
            ErrorCode::UnexpectedChar,
            "unexpected character `@`",
            Span::new(4, 5),
        );
        let rendered = render_diagnostics_plain(&file, &[diagnostic]);
        assert!(rendered.contains("E0001"));
        assert!(rendered.contains("unexpected character"));
    }
}
