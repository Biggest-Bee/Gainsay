use super::temporal::Temporal;
use super::{EdgeId, NodeId, PathStep};
use std::cmp::Ordering;
use std::collections::BTreeMap;

/// A Cypher value. `Float` NaN is treated as equal to NaN and greater than all
/// other floats for ordering purposes (total order, no panics).
#[derive(Clone, Debug)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    List(Vec<Value>),
    Map(BTreeMap<String, Value>),
    Temporal(Temporal),
    Node(NodeId),
    Edge(EdgeId),
    Path(Vec<PathStep>),
    Point(Point),
}

/// A spatial point. `wgs84` selects the coordinate reference system:
/// cartesian (`x`, `y`) vs WGS84 (`x` = longitude, `y` = latitude).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    pub x: f64,
    pub y: f64,
    pub wgs84: bool,
}

impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Value::Null, Value::Null) => true,
            (Value::Bool(a), Value::Bool(b)) => a == b,
            (Value::Int(a), Value::Int(b)) => a == b,
            (Value::Float(a), Value::Float(b)) => a == b || (a.is_nan() && b.is_nan()),
            (Value::Str(a), Value::Str(b)) => a == b,
            (Value::List(a), Value::List(b)) => a == b,
            (Value::Map(a), Value::Map(b)) => a == b,
            (Value::Temporal(a), Value::Temporal(b)) => a == b,
            (Value::Node(a), Value::Node(b)) => a == b,
            (Value::Edge(a), Value::Edge(b)) => a == b,
            (Value::Path(a), Value::Path(b)) => a == b,
            (Value::Point(a), Value::Point(b)) => a == b,
            _ => false,
        }
    }
}
impl Eq for Value {}

/// Total order used for canonicalization (bag comparison, sorting).
/// Variant rank: Null < Bool < Int < Float < Str < List < Node < Edge < Path.
/// This is a canonicalization order, NOT the Cypher ORDER BY order - the
/// executor implements Cypher ordering separately.
impl Ord for Value {
    fn cmp(&self, other: &Self) -> Ordering {
        fn rank(v: &Value) -> u8 {
            match v {
                Value::Null => 0,
                Value::Bool(_) => 1,
                Value::Int(_) => 2,
                Value::Float(_) => 3,
                Value::Str(_) => 4,
                Value::List(_) => 5,
                Value::Map(_) => 9,
                Value::Temporal(_) => 10,
                Value::Node(_) => 6,
                Value::Edge(_) => 7,
                Value::Path(_) => 8,
                Value::Point(_) => 11,
            }
        }
        match rank(self).cmp(&rank(other)) {
            Ordering::Equal => match (self, other) {
                (Value::Bool(a), Value::Bool(b)) => a.cmp(b),
                (Value::Int(a), Value::Int(b)) => a.cmp(b),
                (Value::Float(a), Value::Float(b)) => cmp_f64(*a, *b),
                (Value::Str(a), Value::Str(b)) => a.cmp(b),
                (Value::List(a), Value::List(b)) => a.cmp(b),
                (Value::Map(a), Value::Map(b)) => {
                    // BTreeMap iterates in key order: lexicographic on
                    // (key, value) pairs.
                    let mut ai = a.iter();
                    let mut bi = b.iter();
                    loop {
                        match (ai.next(), bi.next()) {
                            (None, None) => break Ordering::Equal,
                            (None, Some(_)) => break Ordering::Less,
                            (Some(_), None) => break Ordering::Greater,
                            (Some((ak, av)), Some((bk, bv))) => {
                                match ak.cmp(bk).then_with(|| av.cmp(bv)) {
                                    Ordering::Equal => {}
                                    o => break o,
                                }
                            }
                        }
                    }
                }
                (Value::Temporal(a), Value::Temporal(b)) => a.cmp(b),
                (Value::Node(a), Value::Node(b)) => a.cmp(b),
                (Value::Edge(a), Value::Edge(b)) => a.cmp(b),
                (Value::Path(a), Value::Path(b)) => a.cmp(b),
                (Value::Point(a), Value::Point(b)) => {
                    a.x.total_cmp(&b.x).then_with(|| a.y.total_cmp(&b.y))
                }
                _ => Ordering::Equal,
            },
            ord => ord,
        }
    }
}
impl PartialOrd for Value {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn cmp_f64(a: f64, b: f64) -> Ordering {
    match (a.is_nan(), b.is_nan()) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Greater,
        (false, true) => Ordering::Less,
        (false, false) => a.partial_cmp(&b).unwrap_or(Ordering::Equal),
    }
}

impl Value {
    /// True if this value is SQL/Cypher NULL.
    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }

    /// Render as a Cypher literal. Node/Edge/Path values cannot be literals.
    pub fn to_literal(&self) -> Result<String, String> {
        match self {
            Value::Null => Ok("null".into()),
            Value::Bool(b) => Ok(b.to_string()),
            Value::Int(i) => Ok(i.to_string()),
            Value::Float(f) => {
                if f.is_nan() {
                    return Err("NaN cannot be a literal".into());
                }
                if f.is_infinite() {
                    return Err("infinity cannot be a literal".into());
                }
                // Ensure the output parses back as a float, not an int.
                let s = format!("{f}");
                if s.contains(['.', 'e', 'E']) {
                    Ok(s)
                } else {
                    Ok(format!("{s}.0"))
                }
            }
            Value::Str(s) => Ok(quote_string(s)),
            Value::List(xs) => {
                let mut out = String::from("[");
                for (i, x) in xs.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    out.push_str(&x.to_literal()?);
                }
                out.push(']');
                Ok(out)
            }
            Value::Map(m) => {
                let mut out = String::from("{");
                for (i, (k, v)) in m.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    out.push_str(&map_key_literal(k));
                    out.push_str(": ");
                    out.push_str(&v.to_literal()?);
                }
                out.push('}');
                Ok(out)
            }
            Value::Temporal(t) => Ok(t.to_cypher()),
            other => Err(format!("{other:?} is not a literal")),
        }
    }

    /// Maximum nesting depth for list literals (stack-overflow guard).
    pub const MAX_LITERAL_DEPTH: usize = 100;

    /// Parse a Cypher literal (no variables, no property access).
    pub fn parse_literal(src: &str) -> Result<Value, String> {
        Self::parse_literal_depth(src, 0)
    }

    fn parse_literal_depth(src: &str, depth: usize) -> Result<Value, String> {
        if depth > Self::MAX_LITERAL_DEPTH {
            return Err("literal nesting too deep".into());
        }
        let t = src.trim();
        match t {
            "null" => Ok(Value::Null),
            "true" => Ok(Value::Bool(true)),
            "false" => Ok(Value::Bool(false)),
            _ => {
                if t.starts_with('\'') || t.starts_with('"') {
                    return unquote_string(t).map(Value::Str);
                }
                if t.starts_with('[') {
                    let inner = t
                        .strip_prefix('[')
                        .and_then(|s| s.strip_suffix(']'))
                        .ok_or("unterminated list")?;
                    if inner.trim().is_empty() {
                        return Ok(Value::List(vec![]));
                    }
                    let mut items = Vec::new();
                    for part in split_top_level(inner, ',') {
                        items.push(Value::parse_literal_depth(part, depth + 1)?);
                    }
                    return Ok(Value::List(items));
                }
                if t.starts_with('{') {
                    let inner = t
                        .strip_prefix('{')
                        .and_then(|s| s.strip_suffix('}'))
                        .ok_or("unterminated map")?;
                    let mut map = BTreeMap::new();
                    if inner.trim().is_empty() {
                        return Ok(Value::Map(map));
                    }
                    for part in split_top_level(inner, ',') {
                        let (k, v) = part.split_once(':').ok_or("map entry missing ':'")?;
                        let key = unquote_key(k.trim())?;
                        map.insert(key, Value::parse_literal_depth(v, depth + 1)?);
                    }
                    return Ok(Value::Map(map));
                }
                if let Ok(i) = t.parse::<i64>() {
                    return Ok(Value::Int(i));
                }
                if let Ok(f) = t.parse::<f64>() {
                    return Ok(Value::Float(f));
                }
                Err(format!("not a literal: {t}"))
            }
        }
    }
}

/// Split on `sep` at bracket depth 0.
pub(crate) fn split_top_level(s: &str, sep: char) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut in_str: Option<char> = None;
    let mut skip_escape = false;
    let mut start = 0;
    for (i, c) in s.char_indices() {
        if let Some(q) = in_str {
            if c == '\\' {
                // skip the escaped char so \' does not end the string
                skip_escape = true;
                continue;
            }
            if skip_escape {
                skip_escape = false;
                continue;
            }
            if c == q {
                in_str = None;
            }
            continue;
        }
        match c {
            '\'' | '"' | '`' => in_str = Some(c),
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            _ if c == sep && depth == 0 => {
                out.push(&s[start..i]);
                start = i + c.len_utf8();
            }
            _ => {}
        }
    }
    out.push(&s[start..]);
    out
}

/// Map keys print as plain identifiers when possible, else quoted.
fn map_key_literal(k: &str) -> String {
    let ident_ok = {
        let mut chars = k.chars();
        match chars.next() {
            Some(c) if c.is_ascii_alphabetic() || c == '_' => {
                chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
            }
            _ => false,
        }
    };
    if ident_ok {
        k.to_string()
    } else {
        quote_string(k)
    }
}

/// Accept `key`, `'key'`, `"key"` or `` `key` `` as a map key.
fn unquote_key(s: &str) -> Result<String, String> {
    let t = s.trim();
    if t.starts_with('\'') || t.starts_with('"') || t.starts_with('`') {
        unquote_string(t)
    } else {
        Ok(t.to_string())
    }
}

pub fn quote_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for c in s.chars() {
        match c {
            '\'' => out.push_str("\\'"),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{{{:x}}}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('\'');
    out
}

pub fn unquote_string(s: &str) -> Result<String, String> {
    let t = s.trim();
    let q = t
        .chars()
        .next()
        .filter(|c| matches!(c, '\'' | '"' | '`'))
        .ok_or("not a quoted string")?;
    if !t.ends_with(q) || t.len() < 2 {
        return Err("unterminated string".into());
    }
    let inner = &t[1..t.len() - 1];
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some('b') => out.push('\u{8}'),
                Some('f') => out.push('\u{c}'),
                Some('/') => out.push('/'),
                Some('\\') => out.push('\\'),
                Some('\'') => out.push('\''),
                Some('"') => out.push('"'),
                Some('`') => out.push('`'),
                Some(e @ ('u' | 'U')) => {
                    // \uXXXX (4 hex), \UXXXXXXXX (8 hex), or \u{...}
                    let mut hex = String::new();
                    if chars.clone().next() == Some('{') {
                        chars.next();
                        for c2 in chars.by_ref() {
                            if c2 == '}' {
                                break;
                            }
                            hex.push(c2);
                        }
                    } else {
                        let want = if e == 'u' { 4 } else { 8 };
                        for _ in 0..want {
                            match chars.next() {
                                Some(c2) if c2.is_ascii_hexdigit() => hex.push(c2),
                                _ => return Err("bad unicode escape".into()),
                            }
                        }
                    }
                    let cp = u32::from_str_radix(&hex, 16).map_err(|e| e.to_string())?;
                    out.push(char::from_u32(cp).ok_or("bad codepoint")?);
                }
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => return Err("trailing backslash".into()),
            }
        } else {
            out.push(c);
        }
    }
    Ok(out)
}
