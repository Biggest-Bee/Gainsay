//! Lexer for the Gainsay Cypher subset. Produces tokens with byte spans.
#![forbid(unsafe_code)]

use crate::ast::Span;
use crate::error::ParseError;

#[derive(Clone, Debug, PartialEq)]
pub enum Tok {
    Ident(String),  // keywords and identifiers (case preserved)
    BIdent(String), // `backtick ident`
    Int(i64),
    BigInt(i128), // positive integer literal that overflows i64 (e.g. 2^63)
    Float(f64),
    Str(String), // 'single' or "double" quoted
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Comma,
    Colon,
    Semi,
    Dot,
    DotDot,    // ..
    Arrow,     // ->
    LeftArrow, // <-
    Dash,      // -
    Pipe,      // |
    Star,      // *
    Plus,
    Slash,
    Percent,
    Eq, // =
    Ne, // <> or !=
    Lt,
    Le, // <=
    Gt,
    Ge,     // >=
    Tilde,  // =~ regex operator (parsed then rejected as Unsupported)
    Caret,  // ^ exponent (parsed then rejected as Unsupported)
    Dollar, // $ parameter marker
    Eof,
}

#[derive(Clone, Debug)]
pub struct Token {
    pub tok: Tok,
    pub span: Span,
}

pub fn lex(src: &str) -> Result<Vec<Token>, ParseError> {
    let mut lx = Lexer {
        src: src.as_bytes(),
        pos: 0,
    };
    let mut out = Vec::new();
    loop {
        let t = lx.next()?;
        let eof = matches!(t.tok, Tok::Eof);
        out.push(t);
        if eof {
            break;
        }
    }
    Ok(out)
}

struct Lexer<'a> {
    src: &'a [u8],
    pos: usize,
}

impl<'a> Lexer<'a> {
    fn err(&self, pos: usize, msg: impl Into<String>) -> ParseError {
        ParseError::lex(pos, msg.into())
    }

    fn skip_ws(&mut self) {
        loop {
            while self.pos < self.src.len() && self.src[self.pos].is_ascii_whitespace() {
                self.pos += 1;
            }
            if self.src.get(self.pos) == Some(&b'/') {
                match self.src.get(self.pos + 1) {
                    Some(b'/') => {
                        while self.pos < self.src.len() && self.src[self.pos] != b'\n' {
                            self.pos += 1;
                        }
                        continue;
                    }
                    Some(b'*') => {
                        self.pos += 2;
                        while self.pos + 1 < self.src.len()
                            && !(self.src[self.pos] == b'*' && self.src[self.pos + 1] == b'/')
                        {
                            self.pos += 1;
                        }
                        if self.pos + 1 >= self.src.len() {
                            self.pos = self.src.len();
                            return; // unterminated comment: parser will see EOF
                        }
                        self.pos += 2;
                        continue;
                    }
                    _ => {}
                }
            }
            break;
        }
    }

    fn peek(&self, off: usize) -> Option<u8> {
        self.src.get(self.pos + off).copied()
    }

    fn next(&mut self) -> Result<Token, ParseError> {
        self.skip_ws();
        let start = self.pos;
        let Some(&b) = self.src.get(self.pos) else {
            return Ok(Token {
                tok: Tok::Eof,
                span: Span::new(start, start),
            });
        };
        let tok = match b {
            b'(' => {
                self.pos += 1;
                Tok::LParen
            }
            b')' => {
                self.pos += 1;
                Tok::RParen
            }
            b'[' => {
                self.pos += 1;
                Tok::LBracket
            }
            b']' => {
                self.pos += 1;
                Tok::RBracket
            }
            b'{' => {
                self.pos += 1;
                Tok::LBrace
            }
            b'}' => {
                self.pos += 1;
                Tok::RBrace
            }
            b',' => {
                self.pos += 1;
                Tok::Comma
            }
            b':' => {
                self.pos += 1;
                Tok::Colon
            }
            b';' => {
                self.pos += 1;
                Tok::Semi
            }
            b'|' => {
                self.pos += 1;
                Tok::Pipe
            }
            b'*' => {
                self.pos += 1;
                Tok::Star
            }
            b'+' => {
                self.pos += 1;
                Tok::Plus
            }
            b'/' => {
                self.pos += 1;
                Tok::Slash
            }
            b'%' => {
                self.pos += 1;
                Tok::Percent
            }
            b'^' => {
                self.pos += 1;
                Tok::Caret
            }
            b'$' => {
                self.pos += 1;
                Tok::Dollar
            }
            b'.' => {
                if self.peek(1) == Some(b'.') {
                    self.pos += 2;
                    Tok::DotDot
                } else if matches!(self.peek(1), Some(b'0'..=b'9')) {
                    // leading-dot float: .5
                    return self.lex_number(start);
                } else {
                    self.pos += 1;
                    Tok::Dot
                }
            }
            b'-' => {
                if self.peek(1) == Some(b'>') {
                    self.pos += 2;
                    Tok::Arrow
                } else {
                    self.pos += 1;
                    Tok::Dash
                }
            }
            b'<' => {
                if self.peek(1) == Some(b'-') {
                    self.pos += 2;
                    Tok::LeftArrow
                } else if self.peek(1) == Some(b'=') {
                    self.pos += 2;
                    Tok::Le
                } else if self.peek(1) == Some(b'>') {
                    self.pos += 2;
                    Tok::Ne
                } else {
                    self.pos += 1;
                    Tok::Lt
                }
            }
            b'>' => {
                if self.peek(1) == Some(b'=') {
                    self.pos += 2;
                    Tok::Ge
                } else {
                    self.pos += 1;
                    Tok::Gt
                }
            }
            b'=' => {
                if self.peek(1) == Some(b'~') {
                    self.pos += 2;
                    Tok::Tilde
                } else {
                    self.pos += 1;
                    Tok::Eq
                }
            }
            b'!' => {
                if self.peek(1) == Some(b'=') {
                    self.pos += 2;
                    Tok::Ne
                } else {
                    return Err(self.err(start, "unexpected '!'"));
                }
            }
            b'\'' | b'"' => return self.lex_string(start, b, false),
            b'`' => return self.lex_string(start, b, true),
            b'0'..=b'9' => return self.lex_number(start),
            _ => {
                if b == b'_' || b.is_ascii_alphabetic() {
                    let mut end = self.pos;
                    while end < self.src.len() {
                        let c = self.src[end];
                        if c == b'_' || c.is_ascii_alphanumeric() {
                            end += 1;
                        } else {
                            break;
                        }
                    }
                    let s = std::str::from_utf8(&self.src[self.pos..end])
                        .map_err(|_| self.err(start, "bad utf8"))?
                        .to_string();
                    self.pos = end;
                    Tok::Ident(s)
                } else {
                    return Err(self.err(start, format!("unexpected byte {b:#x}")));
                }
            }
        };
        Ok(Token {
            tok,
            span: Span::new(start, self.pos),
        })
    }

    fn lex_string(&mut self, start: usize, quote: u8, is_ident: bool) -> Result<Token, ParseError> {
        let mut i = self.pos + 1;
        loop {
            if i >= self.src.len() {
                return Err(self.err(start, "unterminated string"));
            }
            match self.src[i] {
                b'\\' => i += 2,
                c if c == quote => {
                    i += 1;
                    break;
                }
                _ => i += 1,
            }
        }
        let raw = std::str::from_utf8(&self.src[start..i])
            .map_err(|_| self.err(start, "bad utf8 in string"))?;
        let val = gainsay_graph::unquote_pub(raw).map_err(|m| self.err(start, m))?;
        self.pos = i;
        Ok(Token {
            tok: if is_ident {
                Tok::BIdent(val)
            } else {
                Tok::Str(val)
            },
            span: Span::new(start, i),
        })
    }

    fn lex_number(&mut self, start: usize) -> Result<Token, ParseError> {
        // radix literals: 0x.., 0o.., 0b.. (openCypher integer forms)
        if self.src[self.pos] == b'0'
            && matches!(
                self.src.get(self.pos + 1),
                Some(b'x' | b'X' | b'o' | b'O' | b'b' | b'B')
            )
        {
            let radix = match self.src[self.pos + 1] {
                b'x' | b'X' => 16,
                b'o' | b'O' => 8,
                _ => 2,
            };
            let mut i = self.pos + 2;
            while i < self.src.len() && (self.src[i] as char).is_digit(radix) {
                i += 1;
            }
            if i == self.pos + 2 {
                return Err(self.err(start, "radix literal with no digits"));
            }
            let s = std::str::from_utf8(&self.src[self.pos + 2..i])
                .map_err(|_| self.err(start, "bad utf8 in number"))?;
            let v = i64::from_str_radix(s, radix)
                .map(Tok::Int)
                .or_else(|_| i128::from_str_radix(s, radix).map(Tok::BigInt))
                .map_err(|_| self.err(start, "bad radix integer (overflow?)"))?;
            self.pos = i;
            return Ok(Token {
                tok: v,
                span: Span::new(start, i),
            });
        }
        let mut i = self.pos;
        let mut is_float = false;
        while i < self.src.len() {
            match self.src[i] {
                b'0'..=b'9' => i += 1,
                b'.' => {
                    if self.src.get(i + 1) == Some(&b'.') {
                        break;
                    }
                    is_float = true;
                    i += 1;
                }
                b'e' | b'E' => {
                    is_float = true;
                    i += 1;
                    if matches!(self.src.get(i), Some(b'+') | Some(b'-')) {
                        i += 1;
                    }
                }
                _ => break,
            }
        }
        let s = std::str::from_utf8(&self.src[self.pos..i])
            .map_err(|_| self.err(start, "bad utf8 in number"))?;
        self.pos = i;
        let tok = if is_float {
            let f = s.parse::<f64>().map_err(|_| self.err(start, "bad float"))?;
            if f.is_infinite() {
                return Err(self.err(start, "float literal out of range"));
            }
            Tok::Float(f)
        } else {
            match s.parse::<i64>() {
                Ok(v) => Tok::Int(v),
                Err(_) => s
                    .parse::<i128>()
                    .map(Tok::BigInt)
                    .map_err(|_| self.err(start, "bad integer (overflow?)"))?,
            }
        };
        Ok(Token {
            tok,
            span: Span::new(start, i),
        })
    }
}
