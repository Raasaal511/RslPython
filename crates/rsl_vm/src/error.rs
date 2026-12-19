//! Exceptions on their way through the interpreter.

use std::sync::Arc;

use rsl_diagnostics::{Diagnostic, ErrorCode, SourceFile, Span};

use crate::value::Value;

/// Result of runtime operations.
pub type Result<T = Value> = std::result::Result<T, Box<Raise>>;

/// What was raised.
#[derive(Clone, Debug)]
pub enum Raised {
    /// Error from the runtime. It becomes an exception object when a program catches it.
    Runtime {
        /// Exception class name.
        kind: &'static str,
        /// Message.
        message: String,
    },
    /// Exception object.
    Object(Value),
}

/// Source position of one active call.
#[derive(Clone, Debug)]
pub struct Location {
    /// Function name.
    pub function: String,
    /// Source file.
    pub source: Arc<SourceFile>,
    /// Position in the file.
    pub span: Span,
}

/// Exception with its origin and the calls it passed through.
#[derive(Clone, Debug)]
pub struct Raise {
    /// What was raised.
    pub raised: Raised,
    /// Diagnostic code, when the exception class does not decide it.
    pub code: Option<ErrorCode>,
    /// Where it was raised first.
    pub origin: Option<Location>,
    /// Calls that the exception left, innermost first.
    pub trace: Vec<Location>,
}

/// Creates a runtime error.
#[must_use]
pub fn raise(kind: &'static str, message: impl Into<String>) -> Box<Raise> {
    Box::new(Raise {
        raised: Raised::Runtime {
            kind,
            message: message.into(),
        },
        code: None,
        origin: None,
        trace: Vec::new(),
    })
}

/// Creates a runtime error with a specific diagnostic code.
#[must_use]
pub fn raise_code(kind: &'static str, code: ErrorCode, message: impl Into<String>) -> Box<Raise> {
    let mut raised = raise(kind, message);
    raised.code = Some(code);
    raised
}

/// Creates a `TypeError`.
#[must_use]
pub fn type_error(message: impl Into<String>) -> Box<Raise> {
    raise("TypeError", message)
}

/// Creates a `ValueError`.
#[must_use]
pub fn value_error(message: impl Into<String>) -> Box<Raise> {
    raise("ValueError", message)
}

/// Creates an `HttpError`.
#[must_use]
pub fn http_error(message: impl Into<String>) -> Box<Raise> {
    raise("HttpError", message)
}

impl Raise {
    /// Wraps an exception object.
    #[must_use]
    pub fn object(value: Value) -> Box<Self> {
        Box::new(Self {
            raised: Raised::Object(value),
            code: None,
            origin: None,
            trace: Vec::new(),
        })
    }

    /// Converts an uncaught exception into a diagnostic for `main` source text.
    ///
    /// `text` is the displayed exception, such as `ValueError: bad input`.
    #[must_use]
    pub fn into_diagnostic(self, text: String) -> (Diagnostic, Option<Arc<SourceFile>>) {
        let (code, message) = match self.raised {
            Raised::Runtime { kind, message } => {
                let code = self.code.or(match kind {
                    "NameError" | "UnboundLocalError" => Some(ErrorCode::UndefinedName),
                    "TypeError" | "AttributeError" => Some(ErrorCode::TypeError),
                    "ZeroDivisionError" => Some(ErrorCode::DivisionByZero),
                    "IndexError" => Some(ErrorCode::IndexOutOfRange),
                    "ImportError" => Some(ErrorCode::ImportError),
                    "HttpError" => Some(ErrorCode::HttpError),
                    _ => None,
                });
                code.map_or((ErrorCode::UncaughtException, text), |code| (code, message))
            }
            Raised::Object(_) => (ErrorCode::UncaughtException, text),
        };
        let span = self
            .origin
            .as_ref()
            .map_or_else(|| Span::point(0), |origin| origin.span);
        let mut diagnostic = Diagnostic::error(code, message, span);
        // The innermost call is the origin itself.
        let shown = 8;
        for call in self.trace.iter().skip(1).take(shown) {
            diagnostic = diagnostic.with_note(format!(
                "called from {} at {}:{}",
                call.function,
                call.source.name,
                line_of(&call.source.source, call.span)
            ));
        }
        if self.trace.len() > shown + 1 {
            diagnostic =
                diagnostic.with_note(format!("{} more calls", self.trace.len() - shown - 1));
        }
        (diagnostic, self.origin.map(|origin| origin.source))
    }
}

fn line_of(source: &str, span: Span) -> usize {
    let end = span.range().start.min(source.len());
    source.as_bytes()[..end]
        .iter()
        .filter(|byte| **byte == b'\n')
        .count()
        + 1
}
