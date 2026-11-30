//! Parse errors. Every failure is typed; nothing panics on user input.
#![forbid(unsafe_code)]

use crate::ast::Span;

#[derive(Clone, Debug, PartialEq)]
pub enum ParseError {
    /// Lexical error at a byte offset.
    Lex { pos: usize, msg: String },
    /// Syntactic error: expected X, found Y, at a span.
    Syntax {
        span: Span,
        expected: String,
        found: String,
    },
    /// The input uses a feature outside the supported subset.
    Unsupported { span: Span, feature: String },
    /// The query is empty or has no RETURN clause.
    Empty { span: Span },
}

impl ParseError {
    pub fn lex(pos: usize, msg: impl Into<String>) -> Self {
        Self::Lex {
            pos,
            msg: msg.into(),
        }
    }

    pub fn syntax(span: Span, expected: impl Into<String>, found: impl Into<String>) -> Self {
        Self::Syntax {
            span,
            expected: expected.into(),
            found: found.into(),
        }
    }

    pub fn unsupported(span: Span, feature: impl Into<String>) -> Self {
        Self::Unsupported {
            span,
            feature: feature.into(),
        }
    }

    pub fn empty(span: Span) -> Self {
        Self::Empty { span }
    }

    /// True if this is an Unsupported error (vs a hard parse failure).
    pub fn is_unsupported(&self) -> bool {
        matches!(self, Self::Unsupported { .. })
    }
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Lex { pos, msg } => write!(f, "lex error at byte {pos}: {msg}"),
            Self::Syntax {
                span,
                expected,
                found,
            } => write!(
                f,
                "syntax error at bytes {}..{}: expected {expected}, found {found}",
                span.lo, span.hi
            ),
            Self::Unsupported { span, feature } => write!(
                f,
                "unsupported feature at bytes {}..{}: {feature}",
                span.lo, span.hi
            ),
            Self::Empty { span } => write!(f, "empty query at bytes {}..{}", span.lo, span.hi),
        }
    }
}

impl std::error::Error for ParseError {}
