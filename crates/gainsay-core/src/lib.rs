//! Search loop, configuration and public API.
//!
//! `check(ref, cand)` parses both queries, infers a schema, tries exhaustive
//! small graphs then seeded random graphs (rayon-parallel), and on the first
//! difference shrinks the witness and classifies it. "Equivalent" is never
//! claimed - only "no difference found in N graphs".
#![forbid(unsafe_code)]

use gainsay_diff::{self, DiffClass, DiffConfig, Difference};
use gainsay_exec::{self, ExecConfig, ExecError, ResultSet};
use gainsay_graph::{Graph, to_create_script};
use gainsay_parse::{self, Query};
use rayon::prelude::*;
use serde::Serialize;

/// Top-level configuration.
#[derive(Clone, Debug)]
pub struct CheckConfig {
    pub exec: ExecConfig,
    pub diff: DiffConfig,
    /// Total random trials (in addition to exhaustive-small graphs).
    pub trials: u64,
    pub seed: u64,
    pub max_nodes: usize,
    /// Parallel workers for random trials.
    pub jobs: usize,
    /// Run query-guided graphs for this fraction of trials (0.0-1.0).
    pub guided_fraction: f64,
}

impl Default for CheckConfig {
    fn default() -> Self {
        Self {
            exec: ExecConfig::default(),
            diff: DiffConfig::default(),
            trials: 20_000,
            seed: 42,
            max_nodes: 8,
            jobs: 0, // 0 = rayon default
            guided_fraction: 0.25,
        }
    }
}

/// Payload for `Verdict::Counterexample`.
#[derive(Clone, Debug)]
pub struct Counterexample {
    pub graph: Graph,
    pub create_script: String,
    pub class: DiffClass,
    pub detail: String,
    pub ref_result: Option<ResultSet>,
    pub cand_result: Option<ResultSet>,
    pub ref_error: Option<String>,
    pub cand_error: Option<String>,
    pub seed: u64,
    pub trial: u64,
    pub graphs_tried: u64,
}

/// What `check` concluded. "Equivalent" is never claimed.
#[derive(Clone, Debug)]
pub enum Verdict {
    /// A concrete graph where the queries differ.
    Counterexample(Box<Counterexample>),
    /// No difference found in the explored graphs.
    NoDifferenceFound {
        graphs_tried: u64,
        /// Fraction of trials where the reference query produced rows
        /// (0.0 = blind search, result is weak).
        coverage: f64,
    },
    /// Timeouts/errors prevented a verdict.
    Inconclusive { reason: String, graphs_tried: u64 },
    /// A query uses a feature outside the supported subset.
    Unsupported {
        which: &'static str,
        feature: String,
    },
    /// A query failed to parse.
    ParseError { which: &'static str, error: String },
}

impl Verdict {
    pub fn exit_code(&self) -> i32 {
        match self {
            Verdict::NoDifferenceFound { .. } => 0,
            Verdict::Counterexample { .. } => 1,
            Verdict::Unsupported { .. } | Verdict::ParseError { .. } => 2,
            Verdict::Inconclusive { .. } => 3,
        }
    }

    pub fn is_counterexample(&self) -> bool {
        matches!(self, Verdict::Counterexample { .. })
    }
}

/// Serializable stats for JSON output (schema_version 1).
#[derive(Clone, Debug, Serialize)]
pub struct Stats {
    pub trials: u64,
    pub exhaustive_graphs: u64,
    pub seed: u64,
    pub coverage: f64,
    pub elapsed_ms: u64,
}

/// Serializable verdict for JSON output.
#[derive(Clone, Debug, Serialize)]
pub struct JsonVerdict {
    pub schema_version: u32,
    pub verdict: String,
    pub class: Option<String>,
    pub graph: Option<serde_json::Value>,
    pub create_script: Option<String>,
    pub ref_result: Option<serde_json::Value>,
    pub cand_result: Option<serde_json::Value>,
    pub ref_error: Option<String>,
    pub cand_error: Option<String>,
    pub seed: Option<u64>,
    pub trial: Option<u64>,
    pub stats: Stats,
}

/// Outcome of executing both queries on one graph.
enum PairOutcome {
    /// ref produced at least one row (coverage signal)
    Same {
        ref_nonempty: bool,
    },
    Diff(Difference),
    /// one side errored, other didn't (or errors differ)
    ErrorDiff {
        ref_err: Option<String>,
        cand_err: Option<String>,
    },
    /// at least one side timed out / hit budget: inconclusive, skip
    Skip,
}

fn run_pair(ref_q: &Query, cand_q: &Query, g: &Graph, cfg: &CheckConfig) -> PairOutcome {
    let r1 = gainsay_exec::exec_query(ref_q, g, &cfg.exec);
    let r2 = gainsay_exec::exec_query(cand_q, g, &cfg.exec);
    match (r1, r2) {
        (Ok(a), Ok(b)) => match gainsay_diff::diff_results(&a, &b, &cfg.diff) {
            Some(d) => {
                if d.class == DiffClass::Ambiguous {
                    PairOutcome::Skip
                } else {
                    PairOutcome::Diff(d)
                }
            }
            None => PairOutcome::Same {
                ref_nonempty: !a.rows.is_empty(),
            },
        },
        (Err(e1), Err(e2)) => {
            if error_kind(&e1) == error_kind(&e2) {
                PairOutcome::Same {
                    ref_nonempty: false,
                }
            } else {
                PairOutcome::ErrorDiff {
                    ref_err: Some(e1.to_string()),
                    cand_err: Some(e2.to_string()),
                }
            }
        }
        (Err(e), Ok(_)) => {
            if is_skip_error(&e) {
                PairOutcome::Skip
            } else {
                PairOutcome::ErrorDiff {
                    ref_err: Some(e.to_string()),
                    cand_err: None,
                }
            }
        }
        (Ok(_), Err(e)) => {
            if is_skip_error(&e) {
                PairOutcome::Skip
            } else {
                PairOutcome::ErrorDiff {
                    ref_err: None,
                    cand_err: Some(e.to_string()),
                }
            }
        }
    }
}

fn is_skip_error(e: &ExecError) -> bool {
    matches!(
        e,
        ExecError::Eval(gainsay_exec::EvalError::Timeout)
            | ExecError::Eval(gainsay_exec::EvalError::BudgetExceeded)
    )
}

fn error_kind(e: &ExecError) -> &'static str {
    match e {
        ExecError::Eval(gainsay_exec::EvalError::Timeout) => "timeout",
        ExecError::Eval(gainsay_exec::EvalError::BudgetExceeded) => "budget",
        ExecError::Eval(gainsay_exec::EvalError::Type(_)) => "type",
        ExecError::Eval(gainsay_exec::EvalError::DivByZero) => "div0",
        ExecError::Eval(gainsay_exec::EvalError::Overflow) => "overflow",
        ExecError::Eval(gainsay_exec::EvalError::UnboundVar(_)) => "unbound",
        ExecError::Eval(_) => "eval",
        ExecError::Unsupported(_) => "unsupported",
        ExecError::NoProjection => "noprojection",
    }
}

/// Run the differential check. `ref_src`/`cand_src` are Cypher query texts.
pub fn check(ref_src: &str, cand_src: &str, cfg: &CheckConfig) -> Verdict {
    let ref_q = match gainsay_parse::parse(ref_src) {
        Ok(q) => q,
        Err(e) => {
            return Verdict::ParseError {
                which: "ref",
                error: e.to_string(),
            };
        }
    };
    let cand_q = match gainsay_parse::parse(cand_src) {
        Ok(q) => q,
        Err(e) => {
            return Verdict::ParseError {
                which: "cand",
                error: e.to_string(),
            };
        }
    };
    let schema = gainsay_gen::infer_schema(&ref_q, &cand_q);
    let mut graphs_tried = 0u64;
    let mut nonempty = 0u64;
    let mut skips = 0u64;

    // Phase 1: exhaustive small graphs (deterministic order).
    for g in gainsay_gen::exhaustive_graphs(&schema, cfg.max_nodes.min(3), 400) {
        graphs_tried += 1;
        match run_pair(&ref_q, &cand_q, &g, cfg) {
            PairOutcome::Same { ref_nonempty } => {
                if ref_nonempty {
                    nonempty += 1;
                }
            }
            PairOutcome::Skip => skips += 1,
            PairOutcome::ErrorDiff { ref_err, cand_err } => {
                let (rr, cr) = exec_both(&ref_q, &cand_q, &g, cfg);
                return finish_error_diff(
                    g,
                    cfg.seed,
                    u64::MAX,
                    graphs_tried,
                    ref_err,
                    cand_err,
                    rr,
                    cr,
                );
            }
            PairOutcome::Diff(d) => {
                let g = shrink_witness(&g, &d, &ref_q, &cand_q, cfg);
                let (rr, cr) = exec_both(&ref_q, &cand_q, &g, cfg);
                return finish_diff(g, d, cfg.seed, u64::MAX, graphs_tried, rr, cr);
            }
        }
    }

    // Phase 2: random + guided trials, parallel. Collect per-trial outcomes
    // and pick the LOWEST trial index that differs (deterministic "first").
    let trials = cfg.trials;
    let outcomes: Vec<(u64, TrialHit)> = (0..trials)
        .into_par_iter()
        .map(|t| {
            let guided = (t as f64 / trials.max(1) as f64) < cfg.guided_fraction;
            let g = if guided {
                gainsay_gen::query_guided_graph(&ref_q, &schema, cfg.seed, t)
            } else {
                gainsay_gen::random_graph(&schema, cfg.seed, t, cfg.max_nodes)
            };
            (t, TrialHit::from(run_pair(&ref_q, &cand_q, &g, cfg)))
        })
        .collect();

    // deterministic reduction: lowest trial index wins
    let mut best: Option<(u64, TrialHit)> = None;
    for (t, hit) in outcomes {
        graphs_tried += 1;
        match &hit {
            TrialHit::Same { ref_nonempty } => {
                if *ref_nonempty {
                    nonempty += 1;
                }
            }
            TrialHit::Skip => skips += 1,
            _ => {}
        }
        let better = match (&best, &hit) {
            (None, TrialHit::Diff(_) | TrialHit::ErrorDiff { .. }) => true,
            (Some((bt, _)), TrialHit::Diff(_) | TrialHit::ErrorDiff { .. }) => t < *bt,
            _ => false,
        };
        if better {
            best = Some((t, hit));
        }
    }

    if let Some((t, hit)) = best {
        // regenerate the winning graph deterministically
        let guided = (t as f64 / trials.max(1) as f64) < cfg.guided_fraction;
        let g = if guided {
            gainsay_gen::query_guided_graph(&ref_q, &schema, cfg.seed, t)
        } else {
            gainsay_gen::random_graph(&schema, cfg.seed, t, cfg.max_nodes)
        };
        return match hit {
            TrialHit::Diff(d) => {
                let g = shrink_witness(&g, &d, &ref_q, &cand_q, cfg);
                let (rr, cr) = exec_both(&ref_q, &cand_q, &g, cfg);
                finish_diff(g, d, cfg.seed, t, graphs_tried, rr, cr)
            }
            TrialHit::ErrorDiff { ref_err, cand_err } => {
                let (rr, cr) = exec_both(&ref_q, &cand_q, &g, cfg);
                finish_error_diff(g, cfg.seed, t, graphs_tried, ref_err, cand_err, rr, cr)
            }
            _ => unreachable!(),
        };
    }

    if skips as f64 > graphs_tried as f64 * 0.5 && graphs_tried > 100 {
        return Verdict::Inconclusive {
            reason: format!("{skips}/{graphs_tried} graphs hit resource limits"),
            graphs_tried,
        };
    }

    let coverage = if graphs_tried > 0 {
        nonempty as f64 / graphs_tried as f64
    } else {
        0.0
    };
    Verdict::NoDifferenceFound {
        graphs_tried,
        coverage,
    }
}

enum TrialHit {
    Same {
        ref_nonempty: bool,
    },
    Diff(Difference),
    ErrorDiff {
        ref_err: Option<String>,
        cand_err: Option<String>,
    },
    Skip,
}

impl From<PairOutcome> for TrialHit {
    fn from(o: PairOutcome) -> Self {
        match o {
            PairOutcome::Same { ref_nonempty } => TrialHit::Same { ref_nonempty },
            PairOutcome::Diff(d) => TrialHit::Diff(d),
            PairOutcome::ErrorDiff { ref_err, cand_err } => {
                TrialHit::ErrorDiff { ref_err, cand_err }
            }
            PairOutcome::Skip => TrialHit::Skip,
        }
    }
}

/// Minimize the witness graph while preserving the same diff class.
fn shrink_witness(
    g: &Graph,
    d: &Difference,
    ref_q: &Query,
    cand_q: &Query,
    cfg: &CheckConfig,
) -> Graph {
    let want = d.class.as_str().to_string();
    let pred = |cand: &Graph| -> Option<String> {
        match run_pair(ref_q, cand_q, cand, cfg) {
            PairOutcome::Diff(dd) => Some(dd.class.as_str().to_string()),
            PairOutcome::ErrorDiff { .. } => Some(DiffClass::ErrorDiff.as_str().to_string()),
            _ => None,
        }
    };
    gainsay_shrink::shrink_graph(g, &want, &pred)
}

fn exec_both(
    ref_q: &Query,
    cand_q: &Query,
    g: &Graph,
    cfg: &CheckConfig,
) -> (Option<ResultSet>, Option<ResultSet>) {
    (
        gainsay_exec::exec_query(ref_q, g, &cfg.exec).ok(),
        gainsay_exec::exec_query(cand_q, g, &cfg.exec).ok(),
    )
}

fn finish_diff(
    g: Graph,
    d: Difference,
    seed: u64,
    trial: u64,
    graphs_tried: u64,
    ref_result: Option<ResultSet>,
    cand_result: Option<ResultSet>,
) -> Verdict {
    let create_script = to_create_script(&g).unwrap_or_default();
    Verdict::Counterexample(Box::new(Counterexample {
        graph: g,
        create_script,
        class: d.class,
        detail: d.detail,
        ref_result,
        cand_result,
        ref_error: None,
        cand_error: None,
        seed,
        trial,
        graphs_tried,
    }))
}

#[allow(clippy::too_many_arguments)]
fn finish_error_diff(
    g: Graph,
    seed: u64,
    trial: u64,
    graphs_tried: u64,
    ref_err: Option<String>,
    cand_err: Option<String>,
    ref_result: Option<ResultSet>,
    cand_result: Option<ResultSet>,
) -> Verdict {
    let create_script = to_create_script(&g).unwrap_or_default();
    Verdict::Counterexample(Box::new(Counterexample {
        graph: g,
        create_script,
        class: DiffClass::ErrorDiff,
        detail: "one query errored where the other did not".into(),
        ref_result,
        cand_result,
        ref_error: ref_err,
        cand_error: cand_err,
        seed,
        trial,
        graphs_tried,
    }))
}

/// Serialize a verdict to the versioned JSON shape.
pub fn to_json(v: &Verdict, cfg: &CheckConfig, elapsed_ms: u64) -> JsonVerdict {
    let stats = Stats {
        trials: cfg.trials,
        exhaustive_graphs: 0,
        seed: cfg.seed,
        coverage: match v {
            Verdict::NoDifferenceFound { coverage, .. } => *coverage,
            _ => 0.0,
        },
        elapsed_ms,
    };
    match v {
        Verdict::Counterexample(cex) => {
            let Counterexample {
                graph,
                create_script,
                class,
                detail: _,
                ref_result,
                cand_result,
                ref_error,
                cand_error,
                seed,
                trial,
                graphs_tried,
            } = &**cex;
            JsonVerdict {
                schema_version: 1,
                verdict: "counterexample".into(),
                class: Some(class.as_str().into()),
                graph: Some(serde_json::json!({
                    "nodes": graph.nodes.len(),
                    "edges": graph.edges.len(),
                })),
                create_script: Some(create_script.clone()),
                ref_result: ref_result.as_ref().map(result_set_json),
                cand_result: cand_result.as_ref().map(result_set_json),
                ref_error: ref_error.clone(),
                cand_error: cand_error.clone(),
                seed: Some(*seed),
                trial: Some(*trial),
                stats: Stats {
                    trials: *graphs_tried,
                    ..stats
                },
            }
        }
        Verdict::NoDifferenceFound {
            graphs_tried,
            coverage,
        } => JsonVerdict {
            schema_version: 1,
            verdict: "no_difference_found".into(),
            class: None,
            graph: None,
            create_script: None,
            ref_result: None,
            cand_result: None,
            ref_error: None,
            cand_error: None,
            seed: None,
            trial: None,
            stats: Stats {
                trials: *graphs_tried,
                coverage: *coverage,
                ..stats
            },
        },
        Verdict::Inconclusive {
            reason,
            graphs_tried,
        } => JsonVerdict {
            schema_version: 1,
            verdict: "inconclusive".into(),
            class: None,
            graph: None,
            create_script: None,
            ref_result: None,
            cand_result: None,
            ref_error: Some(reason.clone()),
            cand_error: None,
            seed: None,
            trial: None,
            stats: Stats {
                trials: *graphs_tried,
                ..stats
            },
        },
        Verdict::Unsupported { which, feature } => JsonVerdict {
            schema_version: 1,
            verdict: "unsupported".into(),
            class: None,
            graph: None,
            create_script: None,
            ref_result: None,
            cand_result: None,
            ref_error: Some(format!("{which}: {feature}")),
            cand_error: None,
            seed: None,
            trial: None,
            stats,
        },
        Verdict::ParseError { which, error } => JsonVerdict {
            schema_version: 1,
            verdict: "parse_error".into(),
            class: None,
            graph: None,
            create_script: None,
            ref_result: None,
            cand_result: None,
            ref_error: Some(format!("{which}: {error}")),
            cand_error: None,
            seed: None,
            trial: None,
            stats,
        },
    }
}

fn result_set_json(rs: &ResultSet) -> serde_json::Value {
    serde_json::json!({
        "columns": rs.columns,
        "rows": rs.rows.iter().map(|r| {
            r.iter().map(value_json).collect::<Vec<_>>()
        }).collect::<Vec<_>>(),
        "ordered": rs.ordered,
    })
}

fn value_json(v: &gainsay_graph::Value) -> serde_json::Value {
    use gainsay_graph::Value::*;
    match v {
        Null => serde_json::Value::Null,
        Bool(b) => serde_json::json!(b),
        Int(i) => serde_json::json!(i),
        Float(f) => serde_json::json!(f),
        Str(s) => serde_json::json!(s),
        List(xs) => serde_json::json!(xs.iter().map(value_json).collect::<Vec<_>>()),
        Map(m) => serde_json::json!(
            m.iter()
                .map(|(k, v)| (k.clone(), value_json(v)))
                .collect::<serde_json::Map<String, serde_json::Value>>()
        ),
        Temporal(t) => serde_json::json!({"temporal": t.display()}),
        Node(id) => serde_json::json!({"node": id}),
        Edge(id) => serde_json::json!({"edge": id}),
        Point(p) => serde_json::json!({
            "point": {"x": p.x, "y": p.y, "wgs84": p.wgs84}
        }),
        Path(steps) => serde_json::json!(
            steps
                .iter()
                .map(|s| serde_json::json!({
                    "edge": s.edge, "node": s.node,
                }))
                .collect::<Vec<_>>()
        ),
    }
}

/// Build a `gainsay_gen::Schema` from a JSON description.
///
/// Accepted shape:
/// ```json
/// {
///   "labels": ["Person"],
///   "rel_types": ["KNOWS"],
///   "node_props": {"age": {"kind": "int", "pool": [1, 2, 3]}},
///   "edge_props": {"since": {"kind": "int", "pool": [2020]}}
/// }
/// ```
/// `kind` is one of int|float|string|bool|any; `pool` values are JSON
/// literals (number/string/bool/null/array).
pub fn schema_from_json(src: &str) -> Result<gainsay_gen::Schema, String> {
    let v: serde_json::Value =
        serde_json::from_str(src).map_err(|e| format!("bad schema json: {e}"))?;
    let mut s = gainsay_gen::Schema {
        decoy_label: "__GainsayDecoyLabel".into(),
        decoy_rel: "__GAINSAY_DECOY".into(),
        decoy_prop: "__gainsay_decoy".into(),
        ..Default::default()
    };
    if let Some(arr) = v.get("labels").and_then(|x| x.as_array()) {
        for l in arr.iter().filter_map(|x| x.as_str()) {
            s.labels.insert(l.to_string());
        }
    }
    if let Some(arr) = v.get("rel_types").and_then(|x| x.as_array()) {
        for t in arr.iter().filter_map(|x| x.as_str()) {
            s.rel_types.insert(t.to_string());
        }
    }
    for (section, map) in [
        ("node_props", &mut s.node_props),
        ("edge_props", &mut s.edge_props),
    ] {
        if let Some(obj) = v.get(section).and_then(|x| x.as_object()) {
            for (k, spec) in obj {
                let kind = match spec.get("kind").and_then(|x| x.as_str()) {
                    Some("int") => gainsay_gen::PropKind::Int,
                    Some("float") => gainsay_gen::PropKind::Float,
                    Some("string") | Some("str") => gainsay_gen::PropKind::Str,
                    Some("bool") => gainsay_gen::PropKind::Bool,
                    _ => gainsay_gen::PropKind::Any,
                };
                let mut pool = Vec::new();
                if let Some(arr) = spec.get("pool").and_then(|x| x.as_array()) {
                    for item in arr {
                        if let Some(val) = json_to_value(item) {
                            pool.push(val);
                        }
                    }
                }
                map.insert(k.clone(), gainsay_gen::PropSchema { kind, pool });
            }
        }
    }
    Ok(s)
}

fn json_to_value(v: &serde_json::Value) -> Option<gainsay_graph::Value> {
    use gainsay_graph::Value;
    match v {
        serde_json::Value::Null => Some(Value::Null),
        serde_json::Value::Bool(b) => Some(Value::Bool(*b)),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Some(Value::Int(i))
            } else {
                n.as_f64().map(Value::Float)
            }
        }
        serde_json::Value::String(s) => Some(Value::Str(s.clone())),
        serde_json::Value::Array(xs) => {
            Some(Value::List(xs.iter().filter_map(json_to_value).collect()))
        }
        _ => None,
    }
}
