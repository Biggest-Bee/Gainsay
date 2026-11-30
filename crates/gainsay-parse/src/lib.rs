//! Lexer, parser, AST and pretty-printer for the Gainsay openCypher subset.
#![forbid(unsafe_code)]

mod ast;
mod error;
mod lexer;
mod parser;
mod printer;

pub use ast::*;
pub use error::ParseError;
pub use printer::{expr_string, print_query};

/// Parse a complete Cypher query in the supported subset.
pub fn parse(src: &str) -> Result<Query, ParseError> {
    parser::parse_query(src)
}

/// Parse a `;`-separated script of statements (no RETURN required).
pub fn parse_script(src: &str) -> Result<Vec<Query>, ParseError> {
    parser::parse_script(src)
}
