//! Counterexample graph minimizer.
//!
//! Delta-debugging passes (spec section 9), repeated until a full round makes
//! no progress. A candidate is accepted only if the mismatch still occurs
//! with the same class (default), which keeps the witness focused on the
//! same bug. Fully deterministic.
#![forbid(unsafe_code)]

use gainsay_graph::{Edge, Graph, NodeId, Value};

/// Predicate: does this graph still produce the mismatch? Returns the diff
/// class name when it does (used for same-class enforcement), None otherwise.
pub type StillDiffers<'a> = dyn Fn(&Graph) -> Option<String> + 'a;

/// Shrink `g` while `pred` reports the same class. Deterministic.
pub fn shrink_graph(g: &Graph, want_class: &str, pred: &StillDiffers<'_>) -> Graph {
    let mut cur = g.clone();
    loop {
        let before = describe(&cur);
        cur = pass_edges(&cur, want_class, pred);
        cur = pass_nodes(&cur, want_class, pred);
        cur = pass_props(&cur, want_class, pred);
        cur = pass_labels(&cur, want_class, pred);
        cur = pass_values(&cur, want_class, pred);
        if describe(&cur) == before {
            break;
        }
    }
    cur
}

fn describe(g: &Graph) -> (usize, usize) {
    (g.node_count(), g.edge_count())
}

fn accepts(g: &Graph, want_class: &str, pred: &StillDiffers<'_>) -> bool {
    pred(g).as_deref() == Some(want_class)
}

fn try_replace(
    cur: &mut Graph,
    candidate: Graph,
    want_class: &str,
    pred: &StillDiffers<'_>,
) -> bool {
    if accepts(&candidate, want_class, pred) {
        *cur = candidate;
        true
    } else {
        false
    }
}

// ---------------------------------------------------------------------------
// Pass 1: edge removal (halves, then singles)
// ---------------------------------------------------------------------------

fn pass_edges(g: &Graph, want_class: &str, pred: &StillDiffers<'_>) -> Graph {
    let mut cur = g.clone();
    // chunk removal: try removing halves, quarters, ... of the edge list
    let mut chunk = cur.edges.len() / 2;
    while chunk > 0 {
        let mut i = 0;
        while i < cur.edges.len() {
            let end = (i + chunk).min(cur.edges.len());
            let keep: Vec<Edge> = cur
                .edges
                .iter()
                .enumerate()
                .filter(|(j, _)| *j < i || *j >= end)
                .map(|(_, e)| e.clone())
                .collect();
            if keep.len() != cur.edges.len()
                && let Ok(cand) = Graph::new(cur.nodes.clone(), keep)
                    && try_replace(&mut cur, cand, want_class, pred) {
                        continue; // retry same index on smaller graph
                    }
            i = end;
        }
        chunk /= 2;
    }
    // single-edge removal
    let mut i = 0;
    while i < cur.edges.len() {
        let keep: Vec<Edge> = cur
            .edges
            .iter()
            .enumerate()
            .filter(|(j, _)| *j != i)
            .map(|(_, e)| e.clone())
            .collect();
        if let Ok(cand) = Graph::new(cur.nodes.clone(), keep)
            && try_replace(&mut cur, cand, want_class, pred) {
                continue;
            }
        i += 1;
    }
    cur
}

// ---------------------------------------------------------------------------
// Pass 2: node removal (with incident edges)
// ---------------------------------------------------------------------------

fn pass_nodes(g: &Graph, want_class: &str, pred: &StillDiffers<'_>) -> Graph {
    let mut cur = g.clone();
    let mut i = 0;
    while i < cur.nodes.len() {
        if let Ok(cand) = cur.remove_node(i as NodeId)
            && try_replace(&mut cur, cand, want_class, pred) {
                continue; // indices shifted; retry same i
            }
        i += 1;
    }
    cur
}

// ---------------------------------------------------------------------------
// Pass 3: property removal
// ---------------------------------------------------------------------------

fn pass_props(g: &Graph, want_class: &str, pred: &StillDiffers<'_>) -> Graph {
    let mut cur = g.clone();
    // node props
    for ni in 0..cur.nodes.len() {
        let keys: Vec<String> = cur.nodes[ni].props.keys().cloned().collect();
        for k in keys {
            let mut nodes = cur.nodes.clone();
            nodes[ni].props.remove(&k);
            if let Ok(cand) = Graph::new(nodes, cur.edges.clone())
                && try_replace(&mut cur, cand, want_class, pred) {
                    break; // restart node scan on new graph
                }
        }
    }
    // edge props
    for ei in 0..cur.edges.len() {
        let keys: Vec<String> = cur.edges[ei].props.keys().cloned().collect();
        for k in keys {
            let mut edges = cur.edges.clone();
            edges[ei].props.remove(&k);
            if let Ok(cand) = Graph::new(cur.nodes.clone(), edges)
                && try_replace(&mut cur, cand, want_class, pred) {
                    break;
                }
        }
    }
    cur
}

// ---------------------------------------------------------------------------
// Pass 4: label removal
// ---------------------------------------------------------------------------

fn pass_labels(g: &Graph, want_class: &str, pred: &StillDiffers<'_>) -> Graph {
    let mut cur = g.clone();
    for ni in 0..cur.nodes.len() {
        let labels: Vec<String> = cur.nodes[ni].labels.iter().cloned().collect();
        for l in labels {
            let mut nodes = cur.nodes.clone();
            nodes[ni].labels.remove(&l);
            if let Ok(cand) = Graph::new(nodes, cur.edges.clone())
                && try_replace(&mut cur, cand, want_class, pred) {
                    break;
                }
        }
    }
    cur
}

// ---------------------------------------------------------------------------
// Pass 5: value simplification
// ---------------------------------------------------------------------------

fn simplify_value(v: &Value) -> Option<Value> {
    match v {
        Value::Int(i) => {
            if *i == 0 {
                None
            } else if *i > 0 {
                Some(Value::Int(1))
            } else {
                Some(Value::Int(-1))
            }
        }
        Value::Float(f) => {
            if *f == 0.0 {
                None
            } else {
                Some(Value::Float(f.signum()))
            }
        }
        Value::Str(s) => {
            if s.is_empty() || s == "a" {
                None
            } else {
                Some(Value::Str("a".into()))
            }
        }
        Value::Bool(_) | Value::Null => None,
        Value::List(xs) => {
            if xs.is_empty() {
                None
            } else {
                Some(Value::List(vec![xs[0].clone()]))
            }
        }
        _ => None,
    }
}

fn pass_values(g: &Graph, want_class: &str, pred: &StillDiffers<'_>) -> Graph {
    let mut cur = g.clone();
    for ni in 0..cur.nodes.len() {
        let keys: Vec<String> = cur.nodes[ni].props.keys().cloned().collect();
        for k in keys {
            let old = cur.nodes[ni].props[&k].clone();
            if let Some(simple) = simplify_value(&old)
                && simple != old {
                    let mut nodes = cur.nodes.clone();
                    nodes[ni].props.insert(k, simple);
                    if let Ok(cand) = Graph::new(nodes, cur.edges.clone())
                        && try_replace(&mut cur, cand, want_class, pred) {
                            break;
                        }
                }
        }
    }
    for ei in 0..cur.edges.len() {
        let keys: Vec<String> = cur.edges[ei].props.keys().cloned().collect();
        for k in keys {
            let old = cur.edges[ei].props[&k].clone();
            if let Some(simple) = simplify_value(&old)
                && simple != old {
                    let mut edges = cur.edges.clone();
                    edges[ei].props.insert(k, simple);
                    if let Ok(cand) = Graph::new(cur.nodes.clone(), edges)
                        && try_replace(&mut cur, cand, want_class, pred) {
                            break;
                        }
                }
        }
    }
    cur
}
