use std::fmt;

/// Source location span (1-based line and column) attached to tokens, AST nodes, and diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Span {
    pub line: usize,
    pub column: usize,
}

impl Span {
    pub fn new(line: usize, column: usize) -> Self {
        Self { line, column }
    }
}

/// Distinguishes compile-time (non-catchable) errors from runtime errors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiagnosticKind {
    LexError,
    SyntaxError,
    TypeError,
    NameError,
    SemanticError,
    ParallelSafetyError,
    ImportError,
    IoError,
}

impl fmt::Display for DiagnosticKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DiagnosticKind::LexError => write!(f, "LexError"),
            DiagnosticKind::SyntaxError => write!(f, "SyntaxError"),
            DiagnosticKind::TypeError => write!(f, "TypeError"),
            DiagnosticKind::NameError => write!(f, "NameError"),
            DiagnosticKind::SemanticError => write!(f, "SemanticError"),
            DiagnosticKind::ParallelSafetyError => write!(f, "ParallelSafetyError"),
            DiagnosticKind::ImportError => write!(f, "ImportError"),
            DiagnosticKind::IoError => write!(f, "IoError"),
        }
    }
}

/// A compile-time or CLI diagnostic message with optional source location.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub kind: DiagnosticKind,
    pub message: String,
    pub file: Option<String>,
    pub span: Option<Span>,
}

impl Diagnostic {
    pub fn new(kind: DiagnosticKind, message: impl Into<String>, span: Option<Span>) -> Self {
        Self {
            kind,
            message: message.into(),
            file: None,
            span,
        }
    }

    pub fn with_file(mut self, file: impl Into<String>) -> Self {
        self.file = Some(file.into());
        self
    }

    /// Format a clear, human-readable diagnostic, optionally quoting the source line with a caret.
    pub fn format(&self, source: Option<&str>) -> String {
        let mut out = match (&self.file, self.span) {
            (Some(file), Some(span)) => {
                format!(
                    "{}:{}:{}: {}: {}",
                    file, span.line, span.column, self.kind, self.message
                )
            }
            (Some(file), None) => format!("{}: {}: {}", file, self.kind, self.message),
            (None, Some(span)) => {
                format!(
                    "line {}:{}: {}: {}",
                    span.line, span.column, self.kind, self.message
                )
            }
            (None, None) => format!("{}: {}", self.kind, self.message),
        };

        if let (Some(src), Some(span)) = (source, self.span) {
            if span.line > 0 {
                if let Some(line_text) = src.lines().nth(span.line - 1) {
                    let caret_pad = " ".repeat(span.column.saturating_sub(1));
                    out.push_str(&format!(
                        "\n  |\n{:>3} | {}\n  | {}^",
                        span.line, line_text, caret_pad
                    ));
                }
            }
        }
        out
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.format(None))
    }
}
