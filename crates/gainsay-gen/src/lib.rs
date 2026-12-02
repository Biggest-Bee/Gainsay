//! Schema inference and graph generation.
//!
//! Three modes (spec section 6.4): exhaustive-small, seeded random, and
//! query-guided (instantiate the reference pattern, then perturb).
//! Everything is reproducible from `(seed, trial_index)`.
#![forbid(unsafe_code)]

use gainsay_graph::{Edge, Graph, Node, NodeId, Value};
use gainsay_parse::*;
use rand::Rng;
use rand::SeedableRng;
use rand_chacha::ChaCha8Rng;
use std::collections::{BTreeMap, BTreeSet};

/// Inferred type of a property.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PropKind {
    Int,
    Float,
    Str,
    Bool,
    Any,
}

/// A property's value pool: literals seen in queries plus boundary variants.
#[derive(Clone, Debug)]
pub struct PropSchema {
    pub kind: PropKind,
    /// Candidate values (never contains Null; absence is chosen separately).
    pub pool: Vec<Value>,
}

/// Schema inferred from a query pair, plus decoys.
#[derive(Clone, Debug, Default)]
pub struct Schema {
    pub labels: BTreeSet<String>,
    pub rel_types: BTreeSet<String>,
    pub node_props: BTreeMap<String, PropSchema>,
    pub edge_props: BTreeMap<String, PropSchema>,
    /// Decoy names injected so wrong queries that ignore them still differ.
    pub decoy_label: String,
    pub decoy_rel: String,
    pub decoy_prop: String,
}

const DECOY_LABEL: &str = "__GainsayDecoyLabel";
const DECOY_REL: &str = "__GAINSAY_DECOY";
const DECOY_PROP: &str = "__gainsay_decoy";

/// Infer a schema from two queries (reference + candidate).
pub fn infer_schema(ref_q: &Query, cand_q: &Query) -> Schema {
    let mut s = Schema {
        decoy_label: DECOY_LABEL.into(),
        decoy_rel: DECOY_REL.into(),
        decoy_prop: DECOY_PROP.into(),
        ..Default::default()
    };
    // Pass 1: collect relationship variable names so `r.since` vs `n.name`
    // prop accesses land in the right prop map.
    let mut rel_vars: BTreeSet<String> = BTreeSet::new();
    for q in [ref_q, cand_q] {
        for c in &q.clauses {
            if let Clause::Match(m) = c {
                for p in &m.patterns {
                    for part in &p.parts {
                        if let PatternPart::Rel(r) = part
                            && let Some(v) = &r.var
                        {
                            rel_vars.insert(v.clone());
                        }
                    }
                }
            }
        }
    }

    for q in [ref_q, cand_q] {
        for c in &q.clauses {
            match c {
                Clause::Match(m) => {
                    for p in &m.patterns {
                        for part in &p.parts {
                            match part {
                                PatternPart::Node(n) => {
                                    for l in &n.labels {
                                        s.labels.insert(l.clone());
                                    }
                                    for (k, e) in &n.props {
                                        add_prop(&mut s.node_props, k, e);
                                    }
                                }
                                PatternPart::Rel(r) => {
                                    for t in &r.types {
                                        s.rel_types.insert(t.clone());
                                    }
                                    for (k, e) in &r.props {
                                        add_prop(&mut s.edge_props, k, e);
                                    }
                                }
                            }
                        }
                        if let Some(w) = &m.where_ {
                            walk_expr(w, &mut |e| infer_prop_from_expr(e, &mut s, &rel_vars));
                        }
                    }
                }
                Clause::With(p) | Clause::Return(p) => {
                    for i in &p.items {
                        walk_expr(i, &mut |e| infer_prop_from_expr(e, &mut s, &rel_vars));
                    }
                    if let Some(w) = &p.where_ {
                        walk_expr(w, &mut |e| infer_prop_from_expr(e, &mut s, &rel_vars));
                    }
                    for o in &p.order_by {
                        walk_expr(&o.expr, &mut |e| infer_prop_from_expr(e, &mut s, &rel_vars));
                    }
                }
                Clause::Unwind(u) => {
                    walk_expr(&u.expr, &mut |e| infer_prop_from_expr(e, &mut s, &rel_vars));
                }
                Clause::Create(c) => {
                    for p in &c.patterns {
                        infer_pattern_props(p, &mut s);
                    }
                }
                Clause::Merge(c) => {
                    for p in &c.patterns {
                        infer_pattern_props(p, &mut s);
                    }
                }
                Clause::Set(c) => {
                    for i in &c.items {
                        walk_expr(&i.target, &mut |e| {
                            infer_prop_from_expr(e, &mut s, &rel_vars)
                        });
                        walk_expr(&i.value, &mut |e| {
                            infer_prop_from_expr(e, &mut s, &rel_vars)
                        });
                    }
                }
                Clause::Delete(c) => {
                    for e in &c.exprs {
                        walk_expr(e, &mut |e| infer_prop_from_expr(e, &mut s, &rel_vars));
                    }
                }
                Clause::Remove(c) => {
                    for e in &c.items {
                        walk_expr(e, &mut |e| infer_prop_from_expr(e, &mut s, &rel_vars));
                    }
                }
                Clause::Foreach(f) => {
                    walk_expr(&f.list, &mut |e| infer_prop_from_expr(e, &mut s, &rel_vars));
                    // inner clauses are write-only; infer props they touch
                    for ic in &f.clauses {
                        match ic {
                            Clause::Create(c) => {
                                for p in &c.patterns {
                                    infer_pattern_props(p, &mut s);
                                }
                            }
                            Clause::Merge(c) => {
                                for p in &c.patterns {
                                    infer_pattern_props(p, &mut s);
                                }
                            }
                            Clause::Set(c) => {
                                for i in &c.items {
                                    walk_expr(&i.target, &mut |e| {
                                        infer_prop_from_expr(e, &mut s, &rel_vars)
                                    });
                                    walk_expr(&i.value, &mut |e| {
                                        infer_prop_from_expr(e, &mut s, &rel_vars)
                                    });
                                }
                            }
                            Clause::Delete(c) => {
                                for e in &c.exprs {
                                    walk_expr(e, &mut |e| {
                                        infer_prop_from_expr(e, &mut s, &rel_vars)
                                    });
                                }
                            }
                            Clause::Remove(c) => {
                                for e in &c.items {
                                    walk_expr(e, &mut |e| {
                                        infer_prop_from_expr(e, &mut s, &rel_vars)
                                    });
                                }
                            }
                            Clause::Foreach(n) => {
                                walk_expr(&n.list, &mut |e| {
                                    infer_prop_from_expr(e, &mut s, &rel_vars)
                                });
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
    }
    // pools: boundary neighbors for ints, tiny strings, dedup, cap size
    for props in [&mut s.node_props, &mut s.edge_props] {
        for ps in props.values_mut() {
            ps.pool = build_pool(&ps.pool, ps.kind);
        }
    }
    s
}

/// Collect labels/rel-types/inline-prop schemas from a write-clause pattern.
fn infer_pattern_props(p: &Pattern, s: &mut Schema) {
    for part in &p.parts {
        match part {
            PatternPart::Node(n) => {
                for l in &n.labels {
                    s.labels.insert(l.clone());
                }
                for (k, e) in &n.props {
                    add_prop(&mut s.node_props, k, e);
                }
            }
            PatternPart::Rel(r) => {
                for t in &r.types {
                    s.rel_types.insert(t.clone());
                }
                for (k, e) in &r.props {
                    add_prop(&mut s.edge_props, k, e);
                }
            }
        }
    }
}

fn add_prop(map: &mut BTreeMap<String, PropSchema>, key: &str, expr: &Expr) {
    let entry = map.entry(key.to_string()).or_insert_with(|| PropSchema {
        kind: PropKind::Any,
        pool: Vec::new(),
    });
    if let ExprKind::Lit(v) = &expr.kind {
        let kind = match v {
            Value::Int(_) => PropKind::Int,
            Value::Float(_) => PropKind::Float,
            Value::Str(_) => PropKind::Str,
            Value::Bool(_) => PropKind::Bool,
            _ => PropKind::Any,
        };
        if entry.kind == PropKind::Any {
            entry.kind = kind;
        }
        if !entry.pool.contains(v) {
            entry.pool.push(v.clone());
        }
    }
}

/// Visit every subexpression.
fn walk_expr(e: &Expr, f: &mut impl FnMut(&Expr)) {
    f(e);
    match &e.kind {
        ExprKind::List(xs) => xs.iter().for_each(|x| walk_expr(x, f)),
        ExprKind::Prop { base, .. } => walk_expr(base, f),
        ExprKind::Index { base, idx } => {
            walk_expr(base, f);
            walk_expr(idx, f);
        }
        ExprKind::Slice { base, lower, upper } => {
            walk_expr(base, f);
            if let Some(l) = lower {
                walk_expr(l, f);
            }
            if let Some(u) = upper {
                walk_expr(u, f);
            }
        }
        ExprKind::Unary { expr, .. } => walk_expr(expr, f),
        ExprKind::Binary { left, right, .. } => {
            walk_expr(left, f);
            walk_expr(right, f);
        }
        ExprKind::IsNull { expr, .. } => walk_expr(expr, f),
        ExprKind::In { expr, list, .. } => {
            walk_expr(expr, f);
            walk_expr(list, f);
        }
        ExprKind::StrPred { expr, pattern, .. } => {
            walk_expr(expr, f);
            walk_expr(pattern, f);
        }
        ExprKind::Case {
            operand,
            whens,
            else_,
        } => {
            if let Some(o) = operand {
                walk_expr(o, f);
            }
            for (w, t) in whens {
                walk_expr(w, f);
                walk_expr(t, f);
            }
            if let Some(el) = else_ {
                walk_expr(el, f);
            }
        }
        ExprKind::Call { args, .. } => args.iter().for_each(|a| walk_expr(a, f)),
        _ => {}
    }
}

/// `n.age > 3` implies `age` is numeric; `n.name = 'x'` implies string.
/// Bare `n.name` accesses are recorded with kind Any so generators still
/// produce the property.
fn infer_prop_from_expr(e: &Expr, s: &mut Schema, rel_vars: &BTreeSet<String>) {
    // record the prop name + kind hint from a literal comparison
    let mut record = |key: &str, var: &str, lit: Option<&Value>| {
        let map = if rel_vars.contains(var) {
            &mut s.edge_props
        } else {
            &mut s.node_props
        };
        let ps = map.entry(key.to_string()).or_insert_with(|| PropSchema {
            kind: PropKind::Any,
            pool: vec![],
        });
        if let Some(v) = lit {
            let kind = match v {
                Value::Int(_) => PropKind::Int,
                Value::Float(_) => PropKind::Float,
                Value::Str(_) => PropKind::Str,
                Value::Bool(_) => PropKind::Bool,
                _ => PropKind::Any,
            };
            if ps.kind == PropKind::Any {
                ps.kind = kind;
            }
            if !ps.pool.contains(v) {
                ps.pool.push(v.clone());
            }
        }
    };
    match &e.kind {
        ExprKind::Prop { base, key } => {
            if let ExprKind::Var(v) = &base.kind {
                record(key, v, None);
            }
        }
        ExprKind::Binary {
            op, left, right, ..
        } => {
            if matches!(
                op,
                BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge
            ) {
                for (prop_side, lit_side) in [(left, right), (right, left)] {
                    if let ExprKind::Prop { base, key } = &prop_side.kind
                        && let ExprKind::Var(v) = &base.kind
                        && let ExprKind::Lit(lv) = &lit_side.kind
                    {
                        record(key, v, Some(lv));
                    }
                }
            }
        }
        _ => {}
    }
}

/// Build a tiny value pool: literals + neighbors + canonical fillers.
fn build_pool(lits: &[Value], kind: PropKind) -> Vec<Value> {
    let mut pool: Vec<Value> = Vec::new();
    let mut push = |v: Value| {
        if !pool.contains(&v) && pool.len() < 4 {
            pool.push(v);
        }
    };
    for v in lits {
        push(v.clone());
        if let Value::Int(i) = v {
            push(Value::Int(i - 1));
            push(Value::Int(i + 1));
        }
        if let Value::Float(f) = v {
            push(Value::Float(f - 1.0));
            push(Value::Float(f + 1.0));
        }
    }
    match kind {
        PropKind::Int => {
            push(Value::Int(0));
            push(Value::Int(1));
        }
        PropKind::Float => {
            push(Value::Float(0.0));
            push(Value::Float(1.5));
        }
        PropKind::Str => {
            push(Value::Str(String::new()));
            push(Value::Str("a".into()));
        }
        PropKind::Bool => {
            push(Value::Bool(false));
            push(Value::Bool(true));
        }
        PropKind::Any => {
            push(Value::Int(0));
            push(Value::Str("a".into()));
        }
    }
    pool
}

// ---------------------------------------------------------------------------
// Random generation
// ---------------------------------------------------------------------------

/// Deterministic RNG stream for (seed, trial).
pub fn rng_for(seed: u64, trial: u64) -> ChaCha8Rng {
    let mut h = seed ^ trial.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    h ^= h >> 30;
    h = h.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    h ^= h >> 27;
    h = h.wrapping_mul(0x94D0_49BB_1331_11EB);
    h ^= h >> 31;
    ChaCha8Rng::seed_from_u64(h)
}

/// Generate a random graph. Sizes grow slowly with trial index, capped by
/// `max_nodes`.
pub fn random_graph(schema: &Schema, seed: u64, trial: u64, max_nodes: usize) -> Graph {
    let mut rng = rng_for(seed, trial);
    // small graphs early, growing to max_nodes
    let cap = max_nodes.min(2 + (trial as usize) / 25 + 1);
    let n = if cap == 0 {
        0
    } else {
        rng.random_range(0..=cap)
    };
    gen_graph_of_size(schema, n, &mut rng)
}

fn gen_graph_of_size(schema: &Schema, n: usize, rng: &mut ChaCha8Rng) -> Graph {
    let mut nodes = Vec::with_capacity(n);
    for i in 0..n {
        nodes.push(Node {
            id: i as NodeId,
            labels: random_labels(schema, rng),
            props: random_props(&schema.node_props, schema, rng),
        });
    }
    let mut edges = Vec::new();
    let mut eid = 0u32;
    // include self-loops, parallel and antiparallel edges via per-pair rolls
    for i in 0..n {
        for j in 0..n {
            // expected ~0.25 edge probability per ordered pair
            if rng.random_range(0..4u32) == 0 {
                let ty = random_rel_type(schema, rng);
                let mut e = Edge::new(eid, i as NodeId, j as NodeId, ty);
                eid += 1;
                e.props = random_props(&schema.edge_props, schema, rng);
                edges.push(e);
            }
            // occasional second parallel edge
            if i != j && rng.random_range(0..16u32) == 0 {
                let ty = random_rel_type(schema, rng);
                let mut e = Edge::new(eid, i as NodeId, j as NodeId, ty);
                eid += 1;
                e.props = random_props(&schema.edge_props, schema, rng);
                edges.push(e);
            }
        }
    }
    Graph::from_raw(nodes, edges)
}

fn random_labels(schema: &Schema, rng: &mut ChaCha8Rng) -> BTreeSet<String> {
    let mut labels = BTreeSet::new();
    let all: Vec<&String> = schema.labels.iter().collect();
    for l in &all {
        if rng.random_range(0..3u32) == 0 {
            labels.insert((*l).clone());
        }
    }
    // sometimes multi-label, sometimes decoy, sometimes none
    if rng.random_range(0..8u32) == 0 && !all.is_empty() {
        labels.insert(all[rng.random_range(0..all.len())].clone());
    }
    if rng.random_range(0..10u32) == 0 {
        labels.insert(schema.decoy_label.clone());
    }
    labels
}

fn random_rel_type(schema: &Schema, rng: &mut ChaCha8Rng) -> String {
    let mut types: Vec<&String> = schema.rel_types.iter().collect();
    if types.is_empty() {
        types.push(&schema.decoy_rel);
    }
    if rng.random_range(0..12u32) == 0 {
        schema.decoy_rel.clone()
    } else {
        types[rng.random_range(0..types.len())].clone()
    }
}

fn random_props(
    props: &BTreeMap<String, PropSchema>,
    schema: &Schema,
    rng: &mut ChaCha8Rng,
) -> BTreeMap<String, Value> {
    let mut out = BTreeMap::new();
    for (k, ps) in props {
        // ~55% present; absent is the NULL case we want to exercise
        if rng.random_range(0..100u32) < 55 && !ps.pool.is_empty() {
            let v = &ps.pool[rng.random_range(0..ps.pool.len())];
            out.insert(k.clone(), v.clone());
        }
    }
    if rng.random_range(0..15u32) == 0 {
        let pool = [
            Value::Int(0),
            Value::Int(1),
            Value::Str("x".into()),
            Value::Bool(true),
        ];
        out.insert(
            schema.decoy_prop.clone(),
            pool[rng.random_range(0..pool.len())].clone(),
        );
    }
    out
}

// ---------------------------------------------------------------------------
// Exhaustive-small mode
// ---------------------------------------------------------------------------

/// Deterministic enumeration of small graphs, ordered by increasing node
/// count. Not truly exhaustive over all label/edge combos (that space is
/// astronomical); it enumerates a structured slice: for each node count,
/// label subsets up to size 2 and edge-type choices, capped at `budget`.
pub fn exhaustive_graphs(schema: &Schema, max_nodes: usize, budget: usize) -> Vec<Graph> {
    let mut out = Vec::new();
    let labels: Vec<String> = schema.labels.iter().cloned().collect();
    let types: Vec<String> = schema.rel_types.iter().cloned().collect();
    for n in 0..=max_nodes.min(3) {
        if out.len() >= budget {
            break;
        }
        // label assignments: each node gets 0, 1, or 2 labels (or decoy)
        let label_options: Vec<BTreeSet<String>> = label_subsets(&labels, &schema.decoy_label);
        let combos = label_options.len().pow(n as u32);
        // edge slots: n*n ordered pairs incl. self loops; keep it sparse -
        // enumerate "edge signature" over a few canonical patterns instead of
        // all 2^(n*n) subsets.
        let edge_patterns = edge_signatures(n, &types, &schema.decoy_rel);
        let total = combos.saturating_mul(edge_patterns.len());
        let take = (budget - out.len()).min(total.max(1));
        for idx in 0..take {
            let li = idx % combos;
            let ei = idx / combos;
            if ei >= edge_patterns.len() {
                break;
            }
            let nodes: Vec<Node> = (0..n)
                .map(|i| Node {
                    id: i as NodeId,
                    labels: decode_label_set(li, i, n, &label_options),
                    props: BTreeMap::new(),
                })
                .collect();
            let edges = decode_edges(ei, n, &edge_patterns[ei]);
            out.push(Graph::from_raw(nodes, edges));
        }
    }
    out
}

fn decode_label_set(
    li: usize,
    node: usize,
    _n: usize,
    options: &[BTreeSet<String>],
) -> BTreeSet<String> {
    // mixed-radix decode
    let mut x = li;
    for _ in 0..node {
        x /= options.len();
    }
    options[x % options.len()].clone()
}

fn label_subsets(labels: &[String], decoy: &str) -> Vec<BTreeSet<String>> {
    let mut out = vec![BTreeSet::new()];
    for l in labels {
        out.push(BTreeSet::from([l.clone()]));
    }
    // a couple of multi-label combos
    if labels.len() >= 2 {
        out.push(BTreeSet::from([labels[0].clone(), labels[1].clone()]));
    }
    out.push(BTreeSet::from([decoy.to_string()]));
    out
}

/// Canonical edge signatures: a small set of structural patterns rather than
/// all subsets. Each signature is a list of (src,dst,type_idx).
fn edge_signatures(n: usize, types: &[String], decoy: &str) -> Vec<Vec<(usize, usize, String)>> {
    let mut sigs: Vec<Vec<(usize, usize, String)>> = vec![Vec::new()];
    let ty = |i: usize| {
        if types.is_empty() {
            decoy.to_string()
        } else {
            types[i % types.len()].clone()
        }
    };
    if n >= 1 {
        // self loop
        sigs.push(vec![(0, 0, ty(0))]);
    }
    if n >= 2 {
        sigs.push(vec![(0, 1, ty(0))]);
        sigs.push(vec![(1, 0, ty(0))]); // antiparallel
        sigs.push(vec![(0, 1, ty(0)), (1, 0, ty(1))]); // both directions
        sigs.push(vec![(0, 1, ty(0)), (1, 2.min(n - 1), ty(1))]);
        // parallel edges
        sigs.push(vec![(0, 1, ty(0)), (0, 1, ty(1))]);
    }
    if n >= 3 {
        sigs.push(vec![(0, 1, ty(0)), (1, 2, ty(1)), (0, 2, ty(2))]); // triangle
        sigs.push(vec![(0, 1, ty(0)), (1, 2, ty(0)), (2, 0, ty(0))]); // cycle
    }
    sigs
}

fn decode_edges(_ei: usize, _n: usize, sig: &[(usize, usize, String)]) -> Vec<Edge> {
    sig.iter()
        .enumerate()
        .map(|(i, (s, d, t))| Edge::new(i as u32, *s as NodeId, *d as NodeId, t.clone()))
        .collect()
}

// ---------------------------------------------------------------------------
// Query-guided mode
// ---------------------------------------------------------------------------

/// Build a graph that satisfies the first MATCH pattern of `q` (so the
/// reference returns something), with schema-consistent labels/types/props.
/// Build a graph that satisfies the first MATCH pattern of `q` (so the
/// reference returns something), with schema-consistent labels/types/props.
pub fn instantiate_pattern(q: &Query, schema: &Schema, rng: &mut ChaCha8Rng) -> Graph {
    fallback_instantiate(q, schema, rng)
}

/// Simpler robust instantiation: for each pattern, create one node per node
/// part and one edge per rel part, honoring var reuse.
fn fallback_instantiate(q: &Query, schema: &Schema, rng: &mut ChaCha8Rng) -> Graph {
    let mut nodes: Vec<Node> = Vec::new();
    let mut edges: Vec<Edge> = Vec::new();
    let mut var_node: BTreeMap<String, NodeId> = BTreeMap::new();
    let mut var_edge_type: BTreeMap<String, String> = BTreeMap::new();

    fn ensure_node(
        np: &NodePat,
        schema: &Schema,
        rng: &mut ChaCha8Rng,
        nodes: &mut Vec<Node>,
        var_node: &mut BTreeMap<String, NodeId>,
    ) -> NodeId {
        if let Some(v) = &np.var
            && let Some(&id) = var_node.get(v)
        {
            return id;
        }
        let id = nodes.len() as NodeId;
        let mut labels: BTreeSet<String> = np.labels.iter().cloned().collect();
        if labels.is_empty() {
            // pick a random schema label ~half the time so WHERE predicates
            // and label filters have something to bite on
            if rng.random_range(0..2u32) == 0 && !schema.labels.is_empty() {
                let ls: Vec<&String> = schema.labels.iter().collect();
                labels.insert(ls[rng.random_range(0..ls.len())].clone());
            }
        }
        let mut props = BTreeMap::new();
        for (k, e) in &np.props {
            if let ExprKind::Lit(v) = &e.kind {
                props.insert(k.clone(), v.clone());
            }
        }
        for (k, ps) in &schema.node_props {
            if !props.contains_key(k) && rng.random_range(0..2u32) == 0 && !ps.pool.is_empty() {
                props.insert(
                    k.clone(),
                    ps.pool[rng.random_range(0..ps.pool.len())].clone(),
                );
            }
        }
        nodes.push(Node { id, labels, props });
        if let Some(v) = &np.var {
            var_node.insert(v.clone(), id);
        }
        id
    }

    for c in &q.clauses {
        let Clause::Match(m) = c else { continue };
        if m.optional {
            continue; // optional patterns shouldn't be forced
        }
        for pat in &m.patterns {
            // collect node parts in order and rel parts between them
            let node_parts: Vec<&NodePat> = pat
                .parts
                .iter()
                .filter_map(|p| match p {
                    PatternPart::Node(n) => Some(n),
                    _ => None,
                })
                .collect();
            let rel_parts: Vec<&RelPat> = pat
                .parts
                .iter()
                .filter_map(|p| match p {
                    PatternPart::Rel(r) => Some(r),
                    _ => None,
                })
                .collect();
            let ids: Vec<NodeId> = node_parts
                .iter()
                .map(|np| ensure_node(np, schema, rng, &mut nodes, &mut var_node))
                .collect();
            for (i, rp) in rel_parts.iter().enumerate() {
                if i + 1 >= ids.len() {
                    break;
                }
                let (mut s, mut d) = (ids[i], ids[i + 1]);
                if rp.dir == Dir::In {
                    std::mem::swap(&mut s, &mut d)
                }
                let ty = rp.types.first().cloned().unwrap_or_else(|| {
                    if schema.rel_types.is_empty() {
                        schema.decoy_rel.clone()
                    } else {
                        schema.rel_types.iter().next().unwrap().clone()
                    }
                });
                let mut e = Edge::new(edges.len() as u32, s, d, ty);
                for (k, ex) in &rp.props {
                    if let ExprKind::Lit(v) = &ex.kind {
                        e.props.insert(k.clone(), v.clone());
                    }
                }
                for (k, ps) in &schema.edge_props {
                    if !e.props.contains_key(k)
                        && rng.random_range(0..2u32) == 0
                        && !ps.pool.is_empty()
                    {
                        e.props.insert(
                            k.clone(),
                            ps.pool[rng.random_range(0..ps.pool.len())].clone(),
                        );
                    }
                }
                if let Some(v) = &rp.var {
                    var_edge_type.insert(v.clone(), e.ty.clone());
                }
                edges.push(e);
            }
        }
        break; // first MATCH clause is enough for guidance
    }
    let _ = var_edge_type;
    Graph::from_raw(nodes, edges)
}

/// Query-guided graph: instantiate the reference pattern, then randomly
/// perturb (add/drop a few edges, tweak a prop).
pub fn query_guided_graph(q: &Query, schema: &Schema, seed: u64, trial: u64) -> Graph {
    let mut rng = rng_for(seed, trial);
    let mut g = instantiate_pattern(q, schema, &mut rng);
    // perturb: ~30% chance add one random edge, ~20% drop one
    if rng.random_range(0..10u32) < 3 && g.node_count() >= 2 {
        let n = g.node_count() as u32;
        let s = rng.random_range(0..n);
        let d = rng.random_range(0..n);
        let ty = random_rel_type(schema, &mut rng);
        if let Ok(mut gg) = Graph::new(g.nodes.clone(), {
            let mut es = g.edges.clone();
            es.push(Edge::new(es.len() as u32, s, d, ty));
            es
        }) {
            gg.edges.last_mut().unwrap().props = random_props(&schema.edge_props, schema, &mut rng);
            g = gg;
        }
    }
    if rng.random_range(0..10u32) < 2 && !g.edges.is_empty() {
        let idx = rng.random_range(0..g.edges.len() as u32);
        if let Ok(gg) = g.remove_edge(idx) {
            g = gg;
        }
    }
    g
}
