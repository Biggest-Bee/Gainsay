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

use gainsay_exec::{ExecConfig, exec_query};
use gainsay_graph::Value;
use gainsay_graph::{Graph, parse_create_script};
use gainsay_parse::parse;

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

struct Scenario {
    #[allow(dead_code)]
    file: String,
    name: String,
    steps: Vec<Step>,
    outline: bool,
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
            if let Some(st) = sink.last_mut() {
                st.table.push(cells);
            }
        }
    }
    flush!();
    if let Some(mut s) = cur.take() {
        s.steps.splice(0..0, bg.iter().cloned());
        scenarios.push(s);
    }
    scenarios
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

/// Parse a TCK result cell into a Value. Returns None for cells we cannot
/// represent (node/edge/path descriptors, maps) - the scenario is skipped.
fn cell_value(s: &str) -> Option<Value> {
    let s = s.trim();
    if s.eq_ignore_ascii_case("null") {
        return Some(Value::Null);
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
            match parse_create_script(doc) {
                Ok(g) => ctx.graph = merge_graph(&ctx.graph, &g),
                Err(e) => {
                    skip = Some(format!("SKIP:create script error: {e}"));
                    break;
                }
            }
            continue;
        }
        if text.starts_with("parameters are") {
            skip = Some("SKIP:parameters".into());
            break;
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
                            skip = Some(format!("SKIP:unsupported query: {e}"));
                            break;
                        }
                        Err(_e) => Outcome::ParseErr,
                        Ok(q) => match exec_query(&q, &ctx.graph, &ExecConfig::default()) {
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
                    return finish_cmp(sc, ctx.outcome.take(), &st.table, ordered, sort_lists);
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
    table: &[Vec<String>],
    ordered: bool,
    sort_lists: bool,
) -> Result<String, String> {
    if table.is_empty() {
        return Err("SKIP:empty expectation table".into());
    }
    let header = &table[0];
    let mut expected: Vec<Vec<Value>> = Vec::new();
    for row in &table[1..] {
        let mut vals = Vec::new();
        for c in row {
            match cell_value(c) {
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
    if ordered {
        let a: Vec<String> = actual.iter().map(|r| canon_row(r, sort_lists)).collect();
        let e: Vec<String> = expected.iter().map(|r| canon_row(r, sort_lists)).collect();
        if a != e {
            return Err(format!(
                "FAIL: ordered mismatch\n  expected: {e:?}\n  actual:   {a:?}"
            ));
        }
    } else {
        let mut a: Vec<String> = actual.iter().map(|r| canon_row(r, sort_lists)).collect();
        let mut e: Vec<String> = expected.iter().map(|r| canon_row(r, sort_lists)).collect();
        a.sort();
        e.sort();
        if a != e {
            return Err(format!(
                "FAIL: bag mismatch\n  expected: {e:?}\n  actual:   {a:?}"
            ));
        }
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
