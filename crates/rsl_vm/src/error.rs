//! Exceptions on their way through the interpreter.

use std::io::ErrorKind;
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

impl Location {
    /// Returns true for code of `dataclass`, `logging`, and `testing`. An error there belongs to the caller.
    pub fn is_generated(&self) -> bool {
        self.source.name.starts_with("<dataclass ")
            || matches!(&*self.source.name, "<testing>" | "<logging>")
    }
}

/// Path of a caught exception, kept so that raising it again and logging it show the whole way.
#[derive(Clone, Debug)]
pub struct Origin {
    /// Where it was raised.
    pub location: Location,
    /// Calls that it left, innermost first. The first one is the place itself.
    pub trace: Vec<Location>,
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
    /// An `except` or `finally` block raises it again, and `trace` has the call already.
    pub again: bool,
    /// Facts that explain the error, such as the values of a failed `assert` in a test.
    pub notes: Vec<String>,
    /// What a database said about the error. They become fields of the exception.
    pub details: Vec<(&'static str, String)>,
}

/// Fields of a `PostgresError`.
pub const DETAILS: [&str; 6] = ["code", "detail", "hint", "table", "column", "constraint"];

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
        again: false,
        notes: Vec::new(),
        details: Vec::new(),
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

/// Creates the subclass of `OSError` that tells why a file operation failed.
#[must_use]
pub fn io_error(path: &str, error: &std::io::Error) -> Box<Raise> {
    let kind = match error.kind() {
        ErrorKind::NotFound => "FileNotFoundError",
        ErrorKind::AlreadyExists => "FileExistsError",
        ErrorKind::PermissionDenied => "PermissionError",
        ErrorKind::IsADirectory => "IsADirectoryError",
        ErrorKind::NotADirectory => "NotADirectoryError",
        _ => "OSError",
    };
    let text = error.to_string();
    let message = error.raw_os_error().map_or_else(
        || format!("{text}: {path}"),
        |code| {
            if cfg!(windows)
                && let Some((code, text)) = posix_error(error.kind())
            {
                return format!("[Errno {code}] {text}: '{path}'");
            }
            let text = text.trim_end_matches(&format!(" (os error {code})"));
            format!("[Errno {code}] {text}: '{path}'")
        },
    );
    raise(kind, message)
}

/// Number and text that `open` of Python shows on Windows instead of those of the system.
const fn posix_error(kind: ErrorKind) -> Option<(i32, &'static str)> {
    Some(match kind {
        ErrorKind::NotFound => (2, "No such file or directory"),
        ErrorKind::PermissionDenied => (13, "Permission denied"),
        ErrorKind::AlreadyExists => (17, "File exists"),
        _ => return None,
    })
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
            again: false,
            notes: Vec::new(),
            details: Vec::new(),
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
        for note in self.notes {
            diagnostic = diagnostic.with_note(note);
        }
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

/// Line number of a position, counted from 1.
pub fn line_of(source: &str, span: Span) -> usize {
    let end = span.range().start.min(source.len());
    source.as_bytes()[..end]
        .iter()
        .filter(|byte| **byte == b'\n')
        .count()
        + 1
}
