//! CREATE-script printer and parser.
//!
//! Prints a graph as a single `CREATE ...;` statement and parses it back.
//! The printer emits nodes as `n<id>` and edges as `e<id>` variables; every
//! node pattern is emitted once, edges always directed `->`.
//!
//! Parser accepts a restricted CREATE subset:
//!   CREATE (v:Label {k: v, ...}), (a)-[e:T {..}]->(b), ... ;
//! Multiple CREATE statements separated by `;` are also accepted.
//! Undirected `-[:T]-` relationships are stored as src=left, dst=right.

use super::value::unquote_string;
use super::{Edge, Graph, GraphError, Node, NodeId};
use std::collections::{BTreeMap, BTreeSet};

/// Serialize the graph as a CREATE script.
///
/// Fails with `GraphError::UnsupportedValue` if a property value cannot be
/// represented as a Cypher literal (NaN, infinity, node/edge/path values) -
/// it never silently rewrites data.
pub fn to_create_script(g: &Graph) -> Result<String, GraphError> {
    if g.nodes.is_empty() && g.edges.is_empty() {
        return Ok(String::new());
    }
    let mut parts: Vec<String> = Vec::new();
    // Emit all node patterns first (variables n0..), then all edge patterns.
    // Tombstoned (query-time deleted) entities are omitted; ids stay dense so
    // emitted variable names remain consistent.
    for n in &g.nodes {
        if !g.is_node_deleted(n.id) {
            parts.push(node_pattern(n)?);
        }
    }
    for e in &g.edges {
        if !g.is_edge_deleted(e.id) {
            parts.push(edge_pattern(e)?);
        }
    }
    if parts.is_empty() {
        return Ok(String::new());
    }
    Ok(format!("CREATE {};\n", parts.join(", ")))
}

/// True if `s` can be written as a bare Cypher identifier.
fn is_plain_ident(s: &str) -> bool {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if c == '_' || c.is_ascii_alphabetic() => {}
        _ => return false,
    }
    chars.all(|c| c == '_' || c.is_ascii_alphanumeric())
}

/// Write an identifier, backtick-escaping when it is not a plain identifier.
fn write_ident(s: &str) -> String {
    if is_plain_ident(s) {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len() + 2);
    out.push('`');
    for c in s.chars() {
        match c {
            '`' => out.push_str("\\`"),
            '\\' => out.push_str("\\\\"),
            c => out.push(c),
        }
    }
    out.push('`');
    out
}

fn node_pattern(n: &Node) -> Result<String, GraphError> {
    let mut s = format!("n{}", n.id);
    for l in &n.labels {
        s.push(':');
        s.push_str(&write_ident(l));
    }
    if !n.props.is_empty() {
        s.push_str(&props_literal(&n.props)?);
    }
    Ok(format!("({s})"))
}

fn edge_pattern(e: &Edge) -> Result<String, GraphError> {
    let src = format!("n{}", e.src);
    let dst = format!("n{}", e.dst);
    let mut rel = format!("e{}", e.id);
    rel.push(':');
    rel.push_str(&write_ident(&e.ty));
    if !e.props.is_empty() {
        rel.push_str(&props_literal(&e.props)?);
    }
    Ok(format!("({src})-[{rel}]->({dst})"))
}

fn props_literal(props: &BTreeMap<String, super::Value>) -> Result<String, GraphError> {
    // Neo4j cannot store null property values; skip them so the emitted
    // script round-trips through parse_create_script (which drops them).
    let live: Vec<(&String, &super::Value)> = props.iter().filter(|(_, v)| !v.is_null()).collect();
    if live.is_empty() {
        return Ok(String::new());
    }
    let mut s = String::from(" {");
    for (i, (k, v)) in live.iter().enumerate() {
        if i > 0 {
            s.push_str(", ");
        }
        s.push_str(&write_ident(k));
        s.push_str(": ");
        let lit = v.to_literal().map_err(GraphError::UnsupportedValue)?;
        s.push_str(&lit);
    }
    s.push('}');
    Ok(s)
}

// ---------- parser ----------

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Ident(String),
    /// Backtick-quoted identifier: `my var`
    BIdent(String),
    Str(String),
    Int(i64),
    Float(f64),
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Comma,
    Colon,
    Semi,
    Arrow,     // ->
    LeftArrow, // <-
    Dash,      // -
    Pipe,      // |
    Star,      // *
    DotDot,    // ..
    Eof,
}

struct Lexer<'a> {
    src: &'a [u8],
    pos: usize,
}

impl<'a> Lexer<'a> {
    fn new(s: &'a str) -> Self {
        Self {
            src: s.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.src.len() {
            match self.src[self.pos] {
                b' ' | b'\t' | b'\n' | b'\r' => self.pos += 1,
                b'/' if self.src.get(self.pos + 1) == Some(&b'/') => {
                    while self.pos < self.src.len() && self.src[self.pos] != b'\n' {
                        self.pos += 1;
                    }
                }
                b'/' if self.src.get(self.pos + 1) == Some(&b'*') => {
                    self.pos += 2;
                    while self.pos + 1 < self.src.len()
                        && !(self.src[self.pos] == b'*' && self.src[self.pos + 1] == b'/')
                    {
                        self.pos += 1;
                    }
                    self.pos = (self.pos + 2).min(self.src.len());
                }
                _ => break,
            }
        }
    }

    fn next(&mut self) -> Result<(Tok, usize), GraphError> {
        self.skip_ws();
        let start = self.pos;
        if self.pos >= self.src.len() {
            return Ok((Tok::Eof, start));
        }
        let b = self.src[self.pos];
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
            b'-' => {
                if self.src.get(self.pos + 1) == Some(&b'>') {
                    self.pos += 2;
                    Tok::Arrow
                } else {
                    self.pos += 1;
                    Tok::Dash
                }
            }
            b'<' => {
                if self.src.get(self.pos + 1) == Some(&b'-') {
                    self.pos += 2;
                    Tok::LeftArrow
                } else {
                    return Err(self.err(start, "unexpected '<'"));
                }
            }
            b'.' => {
                if self.src.get(self.pos + 1) == Some(&b'.') {
                    self.pos += 2;
                    Tok::DotDot
                } else {
                    return Err(self.err(start, "unexpected '.'"));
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
                    return Err(self.err(start, &format!("unexpected byte {b:#x}")));
                }
            }
        };
        Ok((tok, start))
    }

    fn lex_string(
        &mut self,
        start: usize,
        quote: u8,
        is_ident: bool,
    ) -> Result<(Tok, usize), GraphError> {
        // Scan for the closing quote honoring backslash escapes, then slice the
        // raw source so multi-byte UTF-8 survives intact.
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
        let val = unquote_string(raw).map_err(|m| self.err(start, &m))?;
        self.pos = i;
        Ok((
            if is_ident {
                Tok::BIdent(val)
            } else {
                Tok::Str(val)
            },
            start,
        ))
    }

    fn lex_number(&mut self, start: usize) -> Result<(Tok, usize), GraphError> {
        let mut i = self.pos;
        let mut is_float = false;
        while i < self.src.len() {
            match self.src[i] {
                b'0'..=b'9' => i += 1,
                b'.' => {
                    if self.src.get(i + 1) == Some(&b'.') {
                        break; // '..' range operator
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
        if is_float {
            s.parse::<f64>()
                .map(|f| (Tok::Float(f), start))
                .map_err(|_| self.err(start, "bad float"))
        } else {
            s.parse::<i64>()
                .map(|n| (Tok::Int(n), start))
                .map_err(|_| self.err(start, "bad integer"))
        }
    }

    fn err(&self, pos: usize, msg: &str) -> GraphError {
        GraphError::Parse {
            pos,
            msg: msg.to_string(),
        }
    }
}

struct Parser<'a> {
    lx: Lexer<'a>,
    tok: Tok,
    tok_pos: usize,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str) -> Result<Self, GraphError> {
        let mut lx = Lexer::new(src);
        let (tok, pos) = lx.next()?;
        Ok(Self {
            lx,
            tok,
            tok_pos: pos,
        })
    }

    fn bump(&mut self) -> Result<Tok, GraphError> {
        let old = std::mem::replace(&mut self.tok, Tok::Eof);
        let (t, p) = self.lx.next()?;
        self.tok = t;
        self.tok_pos = p;
        Ok(old)
    }

    fn expect(&mut self, want: &Tok) -> Result<(), GraphError> {
        if std::mem::discriminant(&self.tok) == std::mem::discriminant(want) {
            self.bump()?;
            Ok(())
        } else {
            Err(GraphError::Parse {
                pos: self.tok_pos,
                msg: format!("expected {want:?}, found {:?}", self.tok),
            })
        }
    }

    fn at_ident(&self, kw: &str) -> bool {
        matches!(&self.tok, Tok::Ident(s) if s.eq_ignore_ascii_case(kw))
    }

    fn eat_ident(&mut self, kw: &str) -> Result<bool, GraphError> {
        if self.at_ident(kw) {
            self.bump()?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn ident(&mut self) -> Result<String, GraphError> {
        match self.bump()? {
            Tok::Ident(s) | Tok::BIdent(s) => Ok(s),
            t => Err(GraphError::Parse {
                pos: self.tok_pos,
                msg: format!("expected identifier, found {t:?}"),
            }),
        }
    }

    /// If the current token can serve as an identifier (plain or backtick),
    /// consume it and return its text.
    fn take_ident(&mut self) -> Result<Option<String>, GraphError> {
        match &self.tok {
            Tok::Ident(s) | Tok::BIdent(s) => {
                let s = s.clone();
                self.bump()?;
                Ok(Some(s))
            }
            _ => Ok(None),
        }
    }
}

/// Parse one CREATE script into a Graph. Accepts multiple `CREATE ...;`
/// statements; whitespace and `//`/`/* */` comments are ignored.
pub fn parse_create_script(src: &str) -> Result<Graph, GraphError> {
    let mut p = Parser::new(src)?;
    let mut nodes: Vec<Node> = Vec::new();
    let mut edges: Vec<super::Edge> = Vec::new();
    // var name -> node id
    let mut vars: BTreeMap<String, NodeId> = BTreeMap::new();

    loop {
        // skip empty statements
        while matches!(p.tok, Tok::Semi) {
            p.bump()?;
        }
        if matches!(p.tok, Tok::Eof) {
            break;
        }
        if !p.eat_ident("CREATE")? {
            return Err(GraphError::Parse {
                pos: p.tok_pos,
                msg: format!("expected CREATE, found {:?}", p.tok),
            });
        }
        // comma-separated patterns until ; or EOF or next CREATE
        loop {
            parse_pattern(&mut p, &mut nodes, &mut edges, &mut vars)?;
            match p.tok {
                Tok::Comma => {
                    p.bump()?;
                }
                Tok::Semi | Tok::Eof => break,
                _ if p.at_ident("CREATE") => break,
                _ => {
                    return Err(GraphError::Parse {
                        pos: p.tok_pos,
                        msg: format!("expected ',' or ';', found {:?}", p.tok),
                    });
                }
            }
        }
    }
    Graph::new(nodes, edges)
}

/// A pattern is: node_pat (rel_pat node_pat)* — parsed left to right.
/// In CREATE context each node_pat either declares a new node (new var or
/// anonymous) or references an existing var.
fn parse_pattern(
    p: &mut Parser,
    nodes: &mut Vec<Node>,
    edges: &mut Vec<super::Edge>,
    vars: &mut BTreeMap<String, NodeId>,
) -> Result<(), GraphError> {
    let first = parse_node_pat(p, nodes, vars)?;
    let mut prev = first;
    loop {
        // relationship? '-' for outgoing, '<-' for incoming.
        let dir = match &p.tok {
            Tok::Dash => {
                p.bump()?;
                Some(Dir::Out)
            }
            Tok::LeftArrow => {
                p.bump()?;
                Some(Dir::In)
            }
            _ => None,
        };
        let Some(dir) = dir else { break };
        // now expect '[' ... ']'
        p.expect(&Tok::LBracket)?;
        let (var, types, props) = parse_rel_body(p)?;
        let _ = var;
        p.expect(&Tok::RBracket)?;
        // direction arrow after ']'
        let arrow = match dir {
            Dir::Out => {
                if matches!(p.tok, Tok::Arrow) {
                    p.bump()?;
                    Arrow::Right
                } else if matches!(p.tok, Tok::Dash) {
                    // undirected `-[:T]-`: store left-to-right
                    p.bump()?;
                    Arrow::Undirected
                } else {
                    return Err(GraphError::Parse {
                        pos: p.tok_pos,
                        msg: format!("expected '->' or '-', found {:?}", p.tok),
                    });
                }
            }
            Dir::In => {
                // '<-[' ... ']-' : we consumed '<-', expect '-' after ']'
                p.expect(&Tok::Dash)?;
                Arrow::Left
            }
        };
        let next = parse_node_pat(p, nodes, vars)?;
        let (src, dst) = match arrow {
            Arrow::Right | Arrow::Undirected => (prev, next),
            Arrow::Left => (next, prev),
        };
        for ty in types {
            let mut e = super::Edge::new(edges.len() as super::EdgeId, src, dst, ty);
            e.props = props.clone();
            edges.push(e);
        }
        prev = next;
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum Dir {
    Out,
    In,
}
#[derive(Clone, Copy)]
enum Arrow {
    Right,
    Left,
    Undirected,
}

/// Parse `( var? :Label* {props}? )`. If var is new/anonymous, append a node.
/// If var exists, verify labels are compatible and merge props.
fn parse_node_pat(
    p: &mut Parser,
    nodes: &mut Vec<Node>,
    vars: &mut BTreeMap<String, NodeId>,
) -> Result<NodeId, GraphError> {
    p.expect(&Tok::LParen)?;
    // optional var
    let var = p.take_ident()?;
    // labels
    let mut labels = BTreeSet::new();
    while matches!(p.tok, Tok::Colon) {
        p.bump()?;
        labels.insert(p.ident()?);
    }
    // props
    let props = if matches!(p.tok, Tok::LBrace) {
        parse_props(p)?
    } else {
        BTreeMap::new()
    };
    p.expect(&Tok::RParen)?;

    if let Some(v) = var {
        if let Some(&id) = vars.get(&v) {
            // existing node: union labels, merge props (new props win)
            let n = &mut nodes[id as usize];
            n.labels.extend(labels);
            for (k, val) in props {
                n.props.insert(k, val);
            }
            return Ok(id);
        }
        let id = nodes.len() as NodeId;
        vars.insert(v, id);
        let mut n = Node::new(id);
        n.labels = labels;
        n.props = props;
        nodes.push(n);
        Ok(id)
    } else {
        let id = nodes.len() as NodeId;
        let mut n = Node::new(id);
        n.labels = labels;
        n.props = props;
        nodes.push(n);
        Ok(id)
    }
}

type RelParts = (Option<String>, Vec<String>, BTreeMap<String, super::Value>);

/// Parse `[ var? :Type(|Type)* {props}? ]` contents (between brackets).
fn parse_rel_body(p: &mut Parser) -> Result<RelParts, GraphError> {
    let var = p.take_ident()?;
    let mut types = Vec::new();
    if matches!(p.tok, Tok::Colon) {
        p.bump()?;
        types.push(p.ident()?);
        while matches!(p.tok, Tok::Pipe) {
            p.bump()?;
            types.push(p.ident()?);
        }
    }
    let props = if matches!(p.tok, Tok::LBrace) {
        parse_props(p)?
    } else {
        BTreeMap::new()
    };
    if types.is_empty() {
        types.push("REL".to_string()); // untyped rel in CREATE: give it a type
    }
    Ok((var, types, props))
}

fn parse_props(p: &mut Parser) -> Result<BTreeMap<String, super::Value>, GraphError> {
    p.expect(&Tok::LBrace)?;
    let mut map = BTreeMap::new();
    if matches!(p.tok, Tok::RBrace) {
        p.bump()?;
        return Ok(map);
    }
    loop {
        // key: identifier (plain or backtick) or string
        let key = match p.bump()? {
            Tok::Ident(s) | Tok::BIdent(s) | Tok::Str(s) => s,
            t => {
                return Err(GraphError::Parse {
                    pos: p.tok_pos,
                    msg: format!("expected property key, found {t:?}"),
                });
            }
        };
        p.expect(&Tok::Colon)?;
        let val = parse_value_d(p, 0)?;
        // Neo4j semantics: a null property value removes/never stores the key
        if !val.is_null() {
            map.insert(key, val);
        }
        match p.tok {
            Tok::Comma => {
                p.bump()?;
            }
            Tok::RBrace => {
                p.bump()?;
                break;
            }
            _ => {
                return Err(GraphError::Parse {
                    pos: p.tok_pos,
                    msg: format!("expected ',' or '}}', found {:?}", p.tok),
                });
            }
        }
    }
    Ok(map)
}

fn parse_value_d(p: &mut Parser, depth: usize) -> Result<super::Value, GraphError> {
    if depth > super::Value::MAX_LITERAL_DEPTH {
        return Err(GraphError::Parse {
            pos: p.tok_pos,
            msg: "value nesting too deep".into(),
        });
    }
    // Negative numeric literals: '-' Int|Float.
    if matches!(p.tok, Tok::Dash) {
        p.bump()?;
        return match p.bump()? {
            Tok::Int(i) => Ok(super::Value::Int(i.checked_neg().ok_or_else(|| {
                GraphError::Parse {
                    pos: p.tok_pos,
                    msg: "integer overflow".into(),
                }
            })?)),
            Tok::Float(f) => Ok(super::Value::Float(-f)),
            t => Err(GraphError::Parse {
                pos: p.tok_pos,
                msg: format!("expected number after '-', found {t:?}"),
            }),
        };
    }
    match p.bump()? {
        Tok::Ident(s) if s.eq_ignore_ascii_case("null") => Ok(super::Value::Null),
        Tok::Ident(s) if s.eq_ignore_ascii_case("true") => Ok(super::Value::Bool(true)),
        Tok::Ident(s) if s.eq_ignore_ascii_case("false") => Ok(super::Value::Bool(false)),
        Tok::Ident(s) => Err(GraphError::Parse {
            pos: p.tok_pos,
            msg: format!("unexpected identifier {s} in value position"),
        }),
        Tok::Str(s) => Ok(super::Value::Str(s)),
        Tok::Int(i) => Ok(super::Value::Int(i)),
        Tok::Float(f) => Ok(super::Value::Float(f)),
        Tok::LBracket => {
            let mut items = Vec::new();
            if matches!(p.tok, Tok::RBracket) {
                p.bump()?;
                return Ok(super::Value::List(items));
            }
            loop {
                items.push(parse_value_d(p, depth + 1)?);
                match p.tok {
                    Tok::Comma => {
                        p.bump()?;
                    }
                    Tok::RBracket => {
                        p.bump()?;
                        break;
                    }
                    _ => {
                        return Err(GraphError::Parse {
                            pos: p.tok_pos,
                            msg: format!("expected ',' or ']', found {:?}", p.tok),
                        });
                    }
                }
            }
            Ok(super::Value::List(items))
        }
        t => Err(GraphError::Parse {
            pos: p.tok_pos,
            msg: format!("expected value, found {t:?}"),
        }),
    }
}
