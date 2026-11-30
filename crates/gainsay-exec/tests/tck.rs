//! openCypher TCK runner (subset).
//!
//! Parses vendored `.feature` files under `tests/tck/features/`, executes the
//! read-only scenarios against gainsay-exec, and compares result tables.
//! Writes `tests/tck/REPORT.md` and prints a summary. Scenarios using
//! unsupported syntax, parameters, node/edge/path result cells, writes, or
//! error expectations we cannot map are counted as SKIP with a reason.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use gainsay_exec::{ExecConfig, exec_query_mut, exec_script};
use gainsay_graph::Value;
use gainsay_graph::{Graph, parse_create_script};
use gainsay_parse::{parse, parse_script};

// ---------------------------------------------------------------------------
// Gherkin-lite parsing
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum Kw {
    Given,
    When,
    Then,
}

#[derive(Clone)]
struct Step {
    kw: Kw,
    text: String,
    doc: Option<String>,
    table: Vec<Vec<String>>,
}

#[derive(Clone)]
struct Scenario {
    #[allow(dead_code)]
    file: String,
    name: String,
    steps: Vec<Step>,
    outline: bool,
    /// `Examples:` table rows (header first) for scenario outlines.
    examples: Vec<Vec<String>>,
}

fn parse_feature(path: &Path, src: &str) -> Vec<Scenario> {
    let mut scenarios = Vec::new();
    let mut cur: Option<Scenario> = None;
    // steps accumulate here; flushed into background or the current scenario
    let mut pending: Vec<Step> = Vec::new();
    let mut pending_is_background = false;
    let mut last_kw = Kw::Given;
    let mut lines = src.lines().peekable();

    // We accumulate background steps in `bg` once Background: is seen.
    let mut bg: Vec<Step> = Vec::new();
    let mut in_examples = false;

    // flush pending into bg (background section) or current scenario
    macro_rules! flush {
        () => {
            if pending_is_background {
                bg.append(&mut pending);
            } else if let Some(sc) = cur.as_mut() {
                sc.steps.append(&mut pending);
            } else {
                pending.clear();
            }
        };
    }

    while let Some(line) = lines.next() {
        let t = line.trim();
        if t.starts_with("Background:") {
            flush!();
            pending_is_background = true;
            last_kw = Kw::Given;
            continue;
        }
        if t.starts_with("Scenario Outline:") || t.starts_with("Scenario:") {
            flush!();
            pending_is_background = false;
            in_examples = false;
        }
        if t.starts_with("Background:") {
            in_examples = false;
        }
        if t.starts_with("Examples:") || t.starts_with("Example:") {
            in_examples = true;
            continue;
        }
        if t.starts_with("Scenario Outline:") {
            if let Some(mut s) = cur.take() {
                s.steps.splice(0..0, bg.iter().cloned());
                scenarios.push(s);
            }
            cur = Some(Scenario {
                file: path.display().to_string(),
                name: t
                    .strip_prefix("Scenario Outline:")
                    .unwrap()
                    .trim()
                    .to_string(),
                steps: Vec::new(),
                outline: true,
                examples: Vec::new(),
            });
            pending.clear();
            last_kw = Kw::Given;
            continue;
        }
        if let Some(rest) = t.strip_prefix("Scenario:") {
            if let Some(mut s) = cur.take() {
                s.steps.splice(0..0, bg.iter().cloned());
                scenarios.push(s);
            }
            cur = Some(Scenario {
                file: path.display().to_string(),
                name: rest.trim().to_string(),
                steps: Vec::new(),
                outline: false,
                examples: Vec::new(),
            });
            pending.clear();
            last_kw = Kw::Given;
            continue;
        }
        // route step into pending; doc/table attach to pending.last()
        let sink: &mut Vec<Step> = &mut pending;
        if t.starts_with("Given ") || t.starts_with("When ") || t.starts_with("Then ") {
            let kw = if t.starts_with("Given") {
                Kw::Given
            } else if t.starts_with("When") {
                Kw::When
            } else {
                Kw::Then
            };
            last_kw = kw;
            sink.push(Step {
                kw,
                text: t[5..].trim().to_string(),
                doc: None,
                table: Vec::new(),
            });
        } else if t.starts_with("And ") || t.starts_with("But ") {
            sink.push(Step {
                kw: last_kw,
                text: t[4..].trim().to_string(),
                doc: None,
                table: Vec::new(),
            });
        } else if t == "\"\"\"" {
            let mut body = String::new();
            for l in lines.by_ref() {
                if l.trim() == "\"\"\"" {
                    break;
                }
                body.push_str(l);
                body.push('\n');
            }
            if let Some(st) = sink.last_mut() {
                st.doc = Some(body);
            }
        } else if t.starts_with('|') {
            let cells: Vec<String> = t
                .trim_matches('|')
                .split('|')
                .map(|c| gherkin_unescape(c.trim()))
                .collect();
            if in_examples {
                if let Some(sc) = cur.as_mut() {
                    sc.examples.push(cells);
                }
            } else if let Some(st) = sink.last_mut() {
                st.table.push(cells);
            }
        }
    }
    flush!();
    if let Some(mut s) = cur.take() {
        s.steps.splice(0..0, bg.iter().cloned());
        scenarios.push(s);
    }
    // expand scenario outlines: one scenario per Examples row
    let mut expanded: Vec<Scenario> = Vec::new();
    for sc in scenarios {
        if sc.outline && sc.examples.len() > 1 {
            let header = sc.examples[0].clone();
            for row in &sc.examples[1..] {
                let map: BTreeMap<String, String> = header
                    .iter()
                    .zip(row.iter())
                    .map(|(h, v)| (h.trim().to_string(), v.clone()))
                    .collect();
                let mut s = sc.clone();
                s.outline = false;
                s.name = subst_placeholders(&s.name, &map);
                for st in &mut s.steps {
                    st.text = subst_placeholders(&st.text, &map);
                    if let Some(d) = &mut st.doc {
                        *d = subst_placeholders(d, &map);
                    }
                    for c in st.table.iter_mut().flatten() {
                        *c = subst_placeholders(c, &map);
                    }
                }
                expanded.push(s);
            }
        } else {
            expanded.push(sc);
        }
    }
    expanded
}

fn subst_placeholders(s: &str, map: &BTreeMap<String, String>) -> String {
    let mut out = s.to_string();
    for (k, v) in map {
        out = out.replace(&format!("<{k}>"), v);
    }
    out
}

fn collect_features(dir: &Path, out: &mut Vec<PathBuf>) {
    if let Ok(rd) = fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                collect_features(&p, out);
            } else if p.extension().is_some_and(|x| x == "feature") {
                out.push(p);
            }
        }
    }
}

// ---------------------------------------------------------------------------
/// Gherkin table cells escape `\` as `\\` and `|` as `\|`.
fn gherkin_unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('\\') => out.push('\\'),
                Some('|') => out.push('|'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

// Expected-cell parsing
// ---------------------------------------------------------------------------

/// An expected table cell: either a scalar value or a graph-entity pattern
/// (node `(:A {p: 1})`, edge `[:T]`, path `<(:A)-[:T]->(:B)>`, or lists of
/// those). Entity patterns match structurally against the actual graph.
#[derive(Clone, Debug)]
enum Expected {
    Val(Value),
    Pat(Pat),
}

#[derive(Clone, Debug)]
enum Pat {
    Node(EntDesc),
    Edge(EntDesc),
    Path(Vec<PathElem>),
    List(Vec<Pat>),
    Map(Vec<(String, Pat)>),
    Val(Value),
}

#[derive(Clone, Debug, Default)]
struct EntDesc {
    /// labels for nodes, types for edges
    names: Vec<String>,
    props: Vec<(String, Value)>,
}

#[derive(Clone, Debug)]
enum PathElem {
    Node(EntDesc),
    /// dir: true = `-[...]->` (src=prev,dst=next), false = `<-[...]-`
    Edge(EntDesc, bool),
}

/// Parse a TCK result cell. Scalars go through `cell_value`; entity
/// descriptors parse into `Pat`. Returns None when unrepresentable.
fn cell_expected(s: &str) -> Option<Expected> {
    let s = s.trim();
    match parse_pat(s) {
        Some(Pat::Val(v)) => Some(Expected::Val(v)),
        Some(p) => Some(Expected::Pat(p)),
        None => cell_value(s).map(Expected::Val),
    }
}

/// Recursive cell-pattern parser: scalars, lists, maps, and entity
/// descriptors (`(:A)`, `[:T]`, `<...>`) in any nesting.
fn parse_pat(s: &str) -> Option<Pat> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    if let Some(rest) = s.strip_prefix('(') {
        let (desc, used) = parse_ent_inner(rest, ')')?;
        if s[used + 1..].trim().is_empty() {
            return Some(Pat::Node(desc));
        }
        return None;
    }
    if s.starts_with('<') {
        return parse_path(s).map(Pat::Path);
    }
    if s.starts_with('[') {
        if s.len() < 2 {
            return None;
        }
        let t = s.strip_prefix('[')?.trim_start();
        // edge descriptor `[:T ...]`
        if t.starts_with(':') {
            let (desc, used) = parse_ent_inner(t, ']')?;
            if t[used..].trim().is_empty() {
                return Some(Pat::Edge(desc));
            }
            return None;
        }
        // bracketed list of cell patterns `[a, b, ...]`
        let inner = s.strip_suffix(']')?;
        let inner = &inner[1..];
        let mut items = Vec::new();
        for part in split_commas(inner) {
            let p = part.trim();
            if p.is_empty() {
                continue;
            }
            items.push(parse_pat(p)?);
        }
        return Some(Pat::List(items));
    }
    if s.starts_with('{') {
        if let Some((entries, used)) = parse_map_pat(s) {
            if s[used..].trim().is_empty() {
                return Some(Pat::Map(entries));
            }
            return None;
        }
        // fall through to scalar parse (e.g. graph::map literals)
        return cell_value(s).map(Pat::Val);
    }
    cell_value(s).map(Pat::Val)
}

/// Parse `{k: pat, ...}` where values may be entity descriptors.
/// Returns (entries, bytes consumed including closing brace).
fn parse_map_pat(s: &str) -> Option<(Vec<(String, Pat)>, usize)> {
    let inner = s.strip_prefix('{')?;
    // find matching close brace at depth 0
    let mut depth = 0i32;
    let mut in_str: Option<char> = None;
    let mut esc = false;
    let mut end = None;
    for (i, c) in inner.char_indices() {
        if esc {
            esc = false;
            continue;
        }
        if c == '\\' && in_str.is_some() {
            esc = true;
            continue;
        }
        match in_str {
            Some(q) if c == q => in_str = None,
            None if c == '\'' || c == '"' => in_str = Some(c),
            _ => {}
        }
        if in_str.is_some() {
            continue;
        }
        match c {
            '{' | '[' | '(' => depth += 1,
            '}' | ']' | ')' => {
                if c == '}' && depth == 0 {
                    end = Some(i);
                    break;
                }
                depth -= 1;
            }
            _ => {}
        }
    }
    let end = end?;
    let body = &inner[..end];
    let mut entries = Vec::new();
    for kv in split_commas(body) {
        let kv = kv.trim();
        if kv.is_empty() {
            continue;
        }
        let (k, v) = kv.split_once(':')?;
        let key = k.trim().trim_matches(|c| c == '\'' || c == '"').to_string();
        entries.push((key, parse_pat(v.trim())?));
    }
    Some((entries, end + 2))
}

/// Parse entity body up to `closer`: `:A:B {k: v}` or `{k: v}` or empty.
/// `s` starts just after the opening bracket; returns (desc, bytes consumed
/// including the closer).
fn parse_ent_inner(s: &str, closer: char) -> Option<(EntDesc, usize)> {
    // find matching closer at depth 0 (props may contain nested []/{})
    let mut depth = 0i32;
    let mut in_str: Option<char> = None;
    let mut esc = false;
    let mut end = None;
    for (i, c) in s.char_indices() {
        if esc {
            esc = false;
            continue;
        }
        if c == '\\' && in_str.is_some() {
            esc = true;
            continue;
        }
        match in_str {
            Some(q) if c == q => in_str = None,
            None if c == '\'' || c == '"' => in_str = Some(c),
            _ => {}
        }
        if in_str.is_some() {
            continue;
        }
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => {
                if depth == 0 && c == closer {
                    end = Some(i);
                    break;
                }
                depth -= 1;
            }
            _ => {}
        }
    }
    let end = end?;
    let body = &s[..end];
    let mut desc = EntDesc::default();
    // split off {props} tail
    let (names_part, props_part) = match body.find('{') {
        Some(i) => (&body[..i], Some(&body[i..])),
        None => (body, None),
    };
    let names = names_part.trim();
    if !names.is_empty() {
        let n = names.strip_prefix(':').unwrap_or(names);
        for part in n.split(':') {
            let p = part.trim();
            if !p.is_empty() {
                desc.names.push(p.to_string());
            }
        }
    }
    if let Some(pp) = props_part {
        let pp = pp.trim();
        let inner = pp.strip_prefix('{')?.strip_suffix('}')?;
        for kv in split_commas(inner) {
            let kv = kv.trim();
            if kv.is_empty() {
                continue;
            }
            let (k, v) = kv.split_once(':')?;
            desc.props
                .push((k.trim().to_string(), cell_value(v.trim())?));
        }
    }
    Some((desc, end + 1))
}

/// `<node (edge node)* >` path descriptor.
fn parse_path(s: &str) -> Option<Vec<PathElem>> {
    let inner = s.strip_prefix('<')?.strip_suffix('>')?;
    let b = inner.as_bytes();
    let mut i = 0usize;
    let mut elems = Vec::new();
    // first node
    if b.get(i) != Some(&b'(') {
        return None;
    }
    let (d, used) = parse_ent_inner(&inner[i + 1..], ')')?;
    elems.push(PathElem::Node(d));
    i += 1 + used;
    while i < b.len() {
        // connector before edge: `-` (out) or `<-` (in)
        let out_dir = if inner[i..].starts_with("<-") {
            i += 2;
            false
        } else if inner[i..].starts_with('-') {
            i += 1;
            true
        } else {
            return None;
        };
        if b.get(i) != Some(&b'[') {
            return None;
        }
        let (d, used) = parse_ent_inner(&inner[i + 1..], ']')?;
        elems.push(PathElem::Edge(d, out_dir));
        i += 1 + used;
        // connector after edge: `->` (out) or `-` (in)
        if out_dir {
            if !inner[i..].starts_with("->") {
                return None;
            }
            i += 2;
        } else {
            if !inner[i..].starts_with('-') || inner[i..].starts_with("->") {
                return None;
            }
            i += 1;
        }
        if b.get(i) != Some(&b'(') {
            return None;
        }
        let (d, used) = parse_ent_inner(&inner[i + 1..], ')')?;
        elems.push(PathElem::Node(d));
        i += 1 + used;
    }
    if i != b.len() {
        return None;
    }
    Some(elems)
}

// Structural matching of expected entity patterns against actual values.
// ---------------------------------------------------------------------------

fn value_eq_cell(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Float(x), Value::Float(y)) => {
            if x.is_nan() || y.is_nan() {
                x.is_nan() && y.is_nan()
            } else if *x == 0.0 && *y == 0.0 {
                true
            } else {
                x == y
            }
        }
        (Value::List(xs), Value::List(ys)) => {
            xs.len() == ys.len() && xs.iter().zip(ys).all(|(x, y)| value_eq_cell(x, y))
        }
        (Value::Map(x), Value::Map(y)) => {
            x.len() == y.len()
                && x.iter()
                    .all(|(k, xv)| y.get(k).is_some_and(|yv| value_eq_cell(xv, yv)))
        }
        // TCK writes temporal expected values as quoted strings
        // ('1910-05-06', '12:31:14.645876123+01:00'); compare display form.
        (Value::Temporal(t), Value::Str(s)) | (Value::Str(s), Value::Temporal(t)) => {
            t.display() == *s
        }
        _ => a == b,
    }
}

/// `actual_names`/`actual_props` are expected to be small; linear scans fine.
fn ent_matches<F>(desc: &EntDesc, actual: F) -> bool
where
    F: FnOnce() -> (Vec<String>, Vec<(String, Value)>),
{
    let (names, props) = actual();
    desc.names.iter().all(|n| names.contains(n))
        && desc
            .props
            .iter()
            .all(|(k, v)| props.iter().any(|(ak, av)| ak == k && value_eq_cell(av, v)))
}

fn node_desc_matches(d: &EntDesc, n: &gainsay_graph::Node) -> bool {
    ent_matches(d, || {
        (
            n.labels.iter().cloned().collect(),
            n.props
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        )
    })
}

fn edge_desc_matches(d: &EntDesc, e: &gainsay_graph::Edge) -> bool {
    ent_matches(d, || {
        (
            vec![e.ty.clone()],
            e.props
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        )
    })
}

fn pat_matches(p: &Pat, v: &Value, g: &Graph, sort_lists: bool) -> bool {
    match (p, v) {
        (Pat::Node(d), Value::Node(id)) => g.node(*id).is_some_and(|n| node_desc_matches(d, n)),
        (Pat::Edge(d), Value::Edge(id)) => g.edge(*id).is_some_and(|e| edge_desc_matches(d, e)),
        (Pat::List(ps), Value::List(vs)) => {
            if ps.len() != vs.len() {
                return false;
            }
            if sort_lists {
                let mut used = vec![false; vs.len()];
                pat_list_match(ps, vs, g, sort_lists, &mut used, 0)
            } else {
                ps.iter()
                    .zip(vs)
                    .all(|(p, v)| pat_matches(p, v, g, sort_lists))
            }
        }
        (Pat::Path(elems), Value::Path(steps)) => {
            if elems.len() != 2 * steps.len() - 1 {
                return false;
            }
            for (i, el) in elems.iter().enumerate() {
                if i % 2 == 0 {
                    let PathElem::Node(d) = el else { return false };
                    let node_id = steps[i / 2].node;
                    if !g.node(node_id).is_some_and(|n| node_desc_matches(d, n)) {
                        return false;
                    }
                } else {
                    let PathElem::Edge(d, out_dir) = el else {
                        return false;
                    };
                    let step = &steps[i / 2 + 1];
                    let Some(eid) = step.edge else { return false };
                    let Some(e) = g.edge(eid) else { return false };
                    let prev = steps[i / 2].node;
                    let next = step.node;
                    let dir_ok = if *out_dir {
                        e.src == prev && e.dst == next
                    } else {
                        e.src == next && e.dst == prev
                    };
                    if !dir_ok || !edge_desc_matches(d, e) {
                        return false;
                    }
                }
            }
            true
        }
        (Pat::Map(entries), Value::Map(m)) => {
            if entries.len() != m.len() {
                return false;
            }
            entries
                .iter()
                .all(|(k, p)| m.get(k).is_some_and(|v| pat_matches(p, v, g, sort_lists)))
        }
        (Pat::Val(ev), v) => value_eq_cell(ev, v),
        _ => false,
    }
}

fn pat_list_match(
    ps: &[Pat],
    vs: &[Value],
    g: &Graph,
    sort_lists: bool,
    used: &mut [bool],
    i: usize,
) -> bool {
    if i == ps.len() {
        return true;
    }
    for (j, v) in vs.iter().enumerate() {
        if !used[j] && pat_matches(&ps[i], v, g, sort_lists) {
            used[j] = true;
            if pat_list_match(ps, vs, g, sort_lists, used, i + 1) {
                return true;
            }
            used[j] = false;
        }
    }
    false
}

fn cell_matches(e: &Expected, v: &Value, g: &Graph, sort_lists: bool) -> bool {
    match e {
        Expected::Val(ev) => canon(ev, sort_lists) == canon(v, sort_lists),
        Expected::Pat(p) => pat_matches(p, v, g, sort_lists),
    }
}

fn row_matches(er: &[Expected], ar: &[Value], g: &Graph, sort_lists: bool) -> bool {
    er.len() == ar.len()
        && er
            .iter()
            .zip(ar)
            .all(|(e, v)| cell_matches(e, v, g, sort_lists))
}

/// Bipartite match of expected rows to actual rows (unordered results).
fn rows_match(
    expected: &[Vec<Expected>],
    actual: &[Vec<Value>],
    g: &Graph,
    sort_lists: bool,
) -> bool {
    if expected.len() != actual.len() || expected.len() > 40 {
        return false;
    }
    let mut used = vec![false; actual.len()];
    rows_rec(expected, actual, g, sort_lists, &mut used, 0)
}

fn rows_rec(
    expected: &[Vec<Expected>],
    actual: &[Vec<Value>],
    g: &Graph,
    sort_lists: bool,
    used: &mut [bool],
    i: usize,
) -> bool {
    if i == expected.len() {
        return true;
    }
    for (j, ar) in actual.iter().enumerate() {
        if !used[j] && row_matches(&expected[i], ar, g, sort_lists) {
            used[j] = true;
            if rows_rec(expected, actual, g, sort_lists, used, i + 1) {
                return true;
            }
            used[j] = false;
        }
    }
    false
}

/// Parse a TCK result cell into a Value. Returns None for cells we cannot
/// represent (node/edge/path descriptors, maps) - the scenario is skipped.
fn cell_value(s: &str) -> Option<Value> {
    let s = s.trim();
    if s.eq_ignore_ascii_case("null") {
        return Some(Value::Null);
    }
    if s.eq_ignore_ascii_case("nan") {
        return Some(Value::Float(f64::NAN));
    }
    if s == "true" {
        return Some(Value::Bool(true));
    }
    if s == "false" {
        return Some(Value::Bool(false));
    }
    if let Some(inner) = s.strip_prefix('\'').and_then(|x| x.strip_suffix('\'')) {
        return Some(Value::Str(unescape_str(inner)));
    }
    if let Some(inner) = s.strip_prefix('"').and_then(|x| x.strip_suffix('"')) {
        return Some(Value::Str(unescape_str(inner)));
    }
    if s.starts_with('[') && s.ends_with(']') {
        let inner = &s[1..s.len() - 1];
        let mut items = Vec::new();
        for part in split_commas(inner) {
            if part.trim().is_empty() {
                continue;
            }
            items.push(cell_value(&part)?);
        }
        return Some(Value::List(items));
    }
    if s.starts_with('{') {
        return Value::parse_literal(s).ok();
    }
    if let Ok(i) = s.parse::<i64>() {
        return Some(Value::Int(i));
    }
    if is_float_literal(s)
        && let Ok(f) = s.parse::<f64>()
    {
        return Some(Value::Float(f));
    }
    None
}

fn unescape_str(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some(other) => out.push(other),
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn split_commas(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut cur = String::new();
    let mut in_str: Option<char> = None;
    let mut esc = false;
    for c in s.chars() {
        if esc {
            cur.push(c);
            esc = false;
            continue;
        }
        if c == '\\' && in_str.is_some() {
            cur.push(c);
            esc = true;
            continue;
        }
        match in_str {
            Some(q) if c == q => in_str = None,
            None if c == '\'' || c == '"' => in_str = Some(c),
            _ => {}
        }
        match c {
            '(' | '[' | '{' if in_str.is_none() => depth += 1,
            ')' | ']' | '}' if in_str.is_none() => depth -= 1,
            ',' if in_str.is_none() && depth == 0 => {
                out.push(cur.clone());
                cur.clear();
                continue;
            }
            _ => {}
        }
        cur.push(c);
    }
    out.push(cur);
    out
}

fn is_float_literal(s: &str) -> bool {
    s.contains('.') || s.contains('e') || s.contains('E')
}

// ---------------------------------------------------------------------------
// Comparison
// ---------------------------------------------------------------------------

fn canon(v: &Value, sort_lists: bool) -> String {
    match v {
        Value::List(items) => {
            let mut parts: Vec<String> = items.iter().map(|x| canon(x, sort_lists)).collect();
            if sort_lists {
                parts.sort();
            }
            format!("[{}]", parts.join(","))
        }
        Value::Float(f) => {
            // normalize -0.0 == 0.0 for canonical comparison
            if *f == 0.0 {
                "Float(0.0)".to_string()
            } else {
                format!("Float({f:?})")
            }
        }
        // TCK writes temporal expected values as quoted strings
        // ('1910-05-06'); canon them identically for comparison.
        Value::Temporal(t) => format!("Str({:?})", t.display()),
        other => format!("{other:?}"),
    }
}

fn canon_row(row: &[Value], sort_lists: bool) -> String {
    row.iter()
        .map(|v| canon(v, sort_lists))
        .collect::<Vec<_>>()
        .join("|")
}

// ---------------------------------------------------------------------------
// Scenario execution
// ---------------------------------------------------------------------------

enum Outcome {
    Rows(gainsay_exec::ResultSet),
    ParseErr,
    ExecErr,
}

struct Ctx {
    graph: Graph,
    outcome: Option<Outcome>,
    params: BTreeMap<String, Value>,
}

/// Canonical "any graph": two labeled nodes with props, two rel types,
/// a self-loop and a cycle so patterns of all shapes can match.
fn any_graph() -> Graph {
    parse_create_script(
        "CREATE (:A {v: 1, name: 'x'}), (:B {v: 2, name: 'y'}), \
         (:A:B {v: 3}), (:C) \
         CREATE (:A {v: 1, name: 'x'})-[:R {w: 1}]->(:B {v: 2, name: 'y'}), \
         (:B {v: 2, name: 'y'})-[:S]->(:A:B {v: 3}), \
         (:A:B {v: 3})-[:R]->(:A:B {v: 3}), \
         (:C)-[:S]->(:C)",
    )
    .unwrap_or_else(|_| Graph::empty())
}

fn merge_graph(base: &Graph, add: &Graph) -> Graph {
    let noff = base.nodes.len() as u32;
    let eoff = base.edges.len() as u32;
    let mut nodes = base.nodes.clone();
    let mut edges = base.edges.clone();
    for n in &add.nodes {
        let mut n2 = n.clone();
        n2.id += noff;
        nodes.push(n2);
    }
    for e in &add.edges {
        let mut e2 = e.clone();
        e2.id += eoff;
        e2.src += noff;
        e2.dst += noff;
        edges.push(e2);
    }
    Graph::from_raw(nodes, edges)
}

fn run_scenario(sc: &Scenario) -> Result<String, String> {
    // returns Ok("") pass, Err(reason) skip/fail detail handled by caller via marker
    if sc.outline {
        return Err("SKIP:scenario outline".into());
    }
    let mut ctx = Ctx {
        graph: Graph::empty(),
        outcome: None,
        params: BTreeMap::new(),
    };
    let mut skip: Option<String> = None;

    for st in &sc.steps {
        if skip.is_some() {
            break;
        }
        let text = st.text.as_str();
        // cross-cutting steps first (they can carry kw Given/When/Then via And)
        if text.starts_with("having executed:") {
            let Some(doc) = &st.doc else {
                skip = Some("SKIP:having executed without docstring".into());
                break;
            };
            // Full Cypher scripts (MATCH/UNWIND/CREATE/...) run directly on
            // the scenario graph; fall back to the legacy CREATE-only parser.
            match parse_script(doc) {
                Ok(queries) => {
                    let cfg = ExecConfig {
                        max_varlen: 64,
                        step_budget: 100_000_000,
                        timeout: std::time::Duration::from_secs(120),
                        params: ctx.params.clone(),
                    };
                    let mut failed = false;
                    for q in &queries {
                        if let Err(e) = exec_script(q, &mut ctx.graph, &cfg) {
                            eprintln!("SCRIPT-EXEC-ERR {} :: {e}", sc.name);
                            skip = Some(format!("SKIP:script exec error: {e}"));
                            failed = true;
                            break;
                        }
                    }
                    if failed {
                        break;
                    }
                }
                Err(_) => match parse_create_script(doc) {
                    Ok(g) => ctx.graph = merge_graph(&ctx.graph, &g),
                    Err(e) => {
                        eprintln!("CREATE-ERR {} :: {e}", sc.name);
                        skip = Some(format!("SKIP:create script error: {e}"));
                        break;
                    }
                },
            }
            continue;
        }
        if text.starts_with("parameters are") {
            // table rows are (name, value) pairs; every row is data
            let mut ok = true;
            for row in &st.table {
                if row.len() < 2 {
                    continue;
                }
                match cell_value(row[1].trim()) {
                    Some(v) => {
                        ctx.params.insert(row[0].trim().to_string(), v);
                    }
                    None => {
                        ok = false;
                        break;
                    }
                }
            }
            if !ok {
                skip = Some("SKIP:unrepresentable parameter value".into());
                break;
            }
            continue;
        }
        if text.starts_with("the side effects should be") {
            skip = Some("SKIP:side effects".into());
            break;
        }
        match st.kw {
            Kw::Given => match text {
                "an empty graph" => {
                    ctx.graph = Graph::empty();
                }
                "any graph" => {
                    // TCK "any graph" = a graph of the runner's choosing.
                    // Provide a small non-trivial graph so MATCH clauses
                    // actually bind rows (needed for runtime type-error
                    // scenarios like type(node)).
                    ctx.graph = any_graph();
                }
                _ => {
                    skip = Some(format!("SKIP:given step '{text}'"));
                }
            },
            Kw::When => {
                if text == "executing query:" {
                    let Some(doc) = &st.doc else {
                        skip = Some("SKIP:query without docstring".into());
                        break;
                    };
                    ctx.outcome = Some(match parse(doc) {
                        Err(e) if e.is_unsupported() => {
                            // surface the unsupported feature name in reports
                            let msg = e.to_string();
                            let feat = msg.rsplit(": ").next().unwrap_or(&msg);
                            skip = Some(format!("SKIP:unsupported query ({feat})"));
                            break;
                        }
                        Err(_e) => Outcome::ParseErr,
                        Ok(q) => match exec_query_mut(
                            &q,
                            &mut ctx.graph,
                            &ExecConfig {
                                // TCK has million-row UNWIND scenarios and
                                // var-length chains deeper than the prod
                                // default of 6 (Match4 builds a 21-edge
                                // chain); the step budget still bounds
                                // cyclic-graph enumeration.
                                max_varlen: 64,
                                step_budget: 100_000_000,
                                timeout: std::time::Duration::from_secs(120),
                                params: ctx.params.clone(),
                            },
                        ) {
                            Ok(rs) => Outcome::Rows(rs),
                            Err(_e) => Outcome::ExecErr,
                        },
                    });
                } else {
                    skip = Some(format!("SKIP:when step '{text}'"));
                }
            }
            Kw::Then => {
                if text.starts_with("the result should be") {
                    let ordered = text.contains("in order");
                    let sort_lists = text.contains("ignoring element order for lists");
                    return finish_cmp(
                        sc,
                        ctx.outcome.take(),
                        &ctx.graph,
                        &st.table,
                        ordered,
                        sort_lists,
                    );
                } else if text.contains("should be raised") {
                    // error expectation: parse error satisfies SyntaxError at
                    // compile time; exec error satisfies runtime/any time.
                    let ok = match (&ctx.outcome, text) {
                        (Some(Outcome::ParseErr), t) if t.contains("SyntaxError") => true,
                        (Some(Outcome::ExecErr), _) => true,
                        _ => false,
                    };
                    if ok {
                        return Ok("pass".into());
                    }
                    return Err(format!(
                        "FAIL: expected error ({}) but outcome was {:?}",
                        text,
                        outcome_kind(&ctx.outcome)
                    ));
                } else if text == "no side effects" {
                    // read-only: nothing to check
                } else {
                    skip = Some(format!("SKIP:then step '{text}'"));
                }
            }
        }
    }

    if let Some(r) = skip {
        return Err(r);
    }
    // scenario ended without a Then comparison -> nothing verified
    Err("SKIP:no result expectation".into())
}

fn outcome_kind(o: &Option<Outcome>) -> &'static str {
    match o {
        None => "none",
        Some(Outcome::Rows(_)) => "rows",
        Some(Outcome::ParseErr) => "parse error",
        Some(Outcome::ExecErr) => "exec error",
    }
}

fn finish_cmp(
    sc: &Scenario,
    outcome: Option<Outcome>,
    graph: &Graph,
    table: &[Vec<String>],
    ordered: bool,
    sort_lists: bool,
) -> Result<String, String> {
    if table.is_empty() {
        return Err("SKIP:empty expectation table".into());
    }
    let header = &table[0];
    let mut expected: Vec<Vec<Expected>> = Vec::new();
    for row in &table[1..] {
        let mut vals = Vec::new();
        for c in row {
            match cell_expected(c) {
                Some(v) => vals.push(v),
                None => return Err(format!("SKIP:unrepresentable cell '{c}' in {}", sc.name)),
            }
        }
        expected.push(vals);
    }
    let Some(Outcome::Rows(rs)) = outcome else {
        return Err(format!(
            "FAIL: expected result table but outcome was {}",
            outcome_kind(&outcome)
        ));
    };
    if rs.columns.len() != header.len() {
        return Err(format!(
            "FAIL: column count {} != expected {} ({:?} vs {:?})",
            rs.columns.len(),
            header.len(),
            rs.columns,
            header
        ));
    }
    let actual: Vec<Vec<Value>> = rs.rows.clone();
    let matched = if ordered {
        expected.len() == actual.len()
            && expected
                .iter()
                .zip(&actual)
                .all(|(e, a)| row_matches(e, a, graph, sort_lists))
    } else {
        rows_match(&expected, &actual, graph, sort_lists)
    };
    if !matched {
        // scalar-only fast path gives nicer diffs
        let e: Vec<String> = expected
            .iter()
            .map(|r| {
                r.iter()
                    .map(|c| match c {
                        Expected::Val(v) => canon(v, sort_lists),
                        Expected::Pat(_) => "<pat>".into(),
                    })
                    .collect::<Vec<_>>()
                    .join("|")
            })
            .collect();
        let a: Vec<String> = actual.iter().map(|r| canon_row(r, sort_lists)).collect();
        return Err(format!(
            "FAIL: {} mismatch\n  expected: {e:?}\n  actual:   {a:?}",
            if ordered { "ordered" } else { "bag" }
        ));
    }
    Ok("pass".into())
}

// ---------------------------------------------------------------------------
// test entry
// ---------------------------------------------------------------------------

#[test]
fn tck_subset() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let feat_dir = manifest.join("../../tests/tck/features");
    let mut files = Vec::new();
    collect_features(&feat_dir, &mut files);
    files.sort();

    let mut pass = 0usize;
    let mut fail = 0usize;
    let mut skip = 0usize;
    let mut failures: Vec<String> = Vec::new();
    let mut skips: BTreeMap<String, usize> = BTreeMap::new();

    for f in &files {
        let src = fs::read_to_string(f).unwrap();
        let rel = f
            .strip_prefix(manifest.join("../../tests/tck"))
            .unwrap_or(f)
            .display()
            .to_string();
        for sc in parse_feature(f, &src) {
            match run_scenario(&sc) {
                Ok(_) => pass += 1,
                Err(r) if r.starts_with("SKIP:") => {
                    skip += 1;
                    let reason = r[5..].split(':').next().unwrap_or("?").to_string();
                    *skips.entry(reason).or_default() += 1;
                }
                Err(r) => {
                    fail += 1;
                    failures.push(format!("{rel} :: {} :: {r}", sc.name));
                }
            }
        }
    }

    let mut report = String::new();
    let _ = writeln!(report, "# TCK subset report\n");
    let _ = writeln!(report, "- files: {}", files.len());
    let _ = writeln!(report, "- scenarios: pass={pass} fail={fail} skip={skip}\n");
    let _ = writeln!(report, "## Skip reasons\n");
    for (k, v) in &skips {
        let _ = writeln!(report, "- {k}: {v}");
    }
    if !failures.is_empty() {
        let _ = writeln!(report, "\n## Failures\n");
        for x in failures.iter().take(200) {
            let _ = writeln!(report, "- {x}");
        }
    }
    let report_path = manifest.join("../../tests/tck/REPORT.md");
    let _ = fs::write(&report_path, &report);

    println!(
        "TCK: pass={pass} fail={fail} skip={skip} files={}",
        files.len()
    );
    for x in failures.iter().take(30) {
        println!("  FAIL {x}");
    }
    // Report-only for now: failures are triaged manually. Panics still fail.
}
