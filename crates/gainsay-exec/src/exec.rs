//! Clause execution: MATCH backtracking, OPTIONAL MATCH, UNWIND, WITH/RETURN
//! projections with aggregation, DISTINCT, ORDER BY, SKIP, LIMIT.
#![forbid(unsafe_code)]

use crate::eval::{
    self, Binding, Ctx, GroupCtx, contains_aggregate, eval, is_aggregate_name, truthy,
};
use crate::{EvalError, ExecConfig, ExecError};
use gainsay_graph::{EdgeId, Graph, NodeId, PathStep, Value};
use gainsay_parse::*;
use std::collections::{BTreeMap, BTreeSet};

/// Query result: column names (positional comparison ignores them by default),
/// rows as value vectors, `ordered` = the final RETURN had ORDER BY.
#[derive(Clone, Debug, PartialEq)]
pub struct ResultSet {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
    pub ordered: bool,
}

/// Internal state while matching one pattern.
#[derive(Clone)]
struct PState {
    binding: Binding,
    /// Edges used so far in this MATCH clause attempt (uniqueness scope).
    used: BTreeSet<EdgeId>,
    /// Endpoint node reached by the previous rel part.
    cur: NodeId,
    /// Path steps accumulated within this pattern.
    path: Vec<PathStep>,
}

pub fn execute(query: &Query, graph: &Graph, cfg: &ExecConfig) -> Result<ResultSet, ExecError> {
    validate(query)?;
    let mut ctx = Ctx::new(graph, cfg);
    let mut table: Vec<Binding> = vec![Binding::new()];

    for (i, clause) in query.clauses.iter().enumerate() {
        match clause {
            Clause::Match(m) => {
                table = exec_match(m, table, &mut ctx)?;
            }
            Clause::Unwind(u) => {
                table = exec_unwind(u, table, &mut ctx)?;
            }
            Clause::With(p) => {
                let (bindings, _, _, _) = run_projection(table, p, &mut ctx)?;
                table = bindings;
            }
            Clause::Return(p) => {
                let (_, columns, rows, ordered) = run_projection(table, p, &mut ctx)?;
                if i + 1 != query.clauses.len() {
                    return Err(ExecError::Unsupported("clauses after RETURN".into()));
                }
                return Ok(ResultSet {
                    columns,
                    rows,
                    ordered,
                });
            }
        }
    }
    Err(ExecError::NoProjection)
}

// ---------------------------------------------------------------------------
// Static validation (compile-time checks per openCypher TCK)
// ---------------------------------------------------------------------------

fn verr(msg: impl Into<String>) -> ExecError {
    ExecError::Eval(EvalError::Type(msg.into()))
}

/// All variable names referenced anywhere inside an expression.
fn expr_vars(e: &Expr, out: &mut BTreeSet<String>) {
    match &e.kind {
        ExprKind::Lit(_) => {}
        ExprKind::Var(v) => {
            out.insert(v.clone());
        }
        ExprKind::List(xs) => xs.iter().for_each(|x| expr_vars(x, out)),
        ExprKind::Prop { base, .. } | ExprKind::LabelTest { expr: base, .. } => {
            expr_vars(base, out)
        }
        ExprKind::Index { base, idx } => {
            expr_vars(base, out);
            expr_vars(idx, out);
        }
        ExprKind::Unary { expr, .. } => expr_vars(expr, out),
        ExprKind::Binary { left, right, .. } => {
            expr_vars(left, out);
            expr_vars(right, out);
        }
        ExprKind::IsNull { expr, .. } => expr_vars(expr, out),
        ExprKind::In { expr, list, .. } => {
            expr_vars(expr, out);
            expr_vars(list, out);
        }
        ExprKind::StrPred { expr, pattern, .. } => {
            expr_vars(expr, out);
            expr_vars(pattern, out);
        }
        ExprKind::Case {
            operand,
            whens,
            else_,
        } => {
            if let Some(o) = operand {
                expr_vars(o, out);
            }
            for (w, t) in whens {
                expr_vars(w, out);
                expr_vars(t, out);
            }
            if let Some(el) = else_ {
                expr_vars(el, out);
            }
        }
        ExprKind::Call { args, .. } => args.iter().for_each(|a| expr_vars(a, out)),
    }
}

fn check_vars(e: &Expr, scope: &BTreeSet<String>, what: &str) -> Result<(), ExecError> {
    let mut vs = BTreeSet::new();
    expr_vars(e, &mut vs);
    for v in vs {
        if !scope.contains(&v) {
            return Err(verr(format!("undefined variable `{v}` in {what}")));
        }
    }
    Ok(())
}

/// Names a projection item binds downstream (alias or bare variable).
fn proj_bind_names(p: &Projection) -> Vec<Option<String>> {
    p.items
        .iter()
        .zip(&p.aliases)
        .map(|(e, a)| {
            a.clone().or_else(|| match &e.kind {
                ExprKind::Var(v) => Some(v.clone()),
                _ => None,
            })
        })
        .collect()
}

fn validate(query: &Query) -> Result<(), ExecError> {
    let mut scope: BTreeSet<String> = BTreeSet::new();
    for clause in &query.clauses {
        match clause {
            Clause::Match(m) => {
                for pat in &m.patterns {
                    // pass 1: bind all vars + check rel uniqueness
                    if let Some(pv) = &pat.path_var {
                        scope.insert(pv.clone());
                    }
                    let mut rel_vars = BTreeSet::new();
                    for part in &pat.parts {
                        match part {
                            PatternPart::Node(n) => {
                                if let Some(v) = &n.var {
                                    scope.insert(v.clone());
                                }
                            }
                            PatternPart::Rel(r) => {
                                if let Some(v) = &r.var {
                                    if !rel_vars.insert(v.clone()) {
                                        return Err(verr(format!(
                                            "relationship `{v}` bound twice in one pattern"
                                        )));
                                    }
                                    scope.insert(v.clone());
                                }
                            }
                        }
                    }
                    // pass 2: inline property exprs see the full pattern scope
                    for part in &pat.parts {
                        let props: &[(String, Expr)] = match part {
                            PatternPart::Node(n) => &n.props,
                            PatternPart::Rel(r) => &r.props,
                        };
                        for (_, e) in props {
                            check_vars(e, &scope, "pattern property")?;
                        }
                    }
                }
                if let Some(w) = &m.where_ {
                    if contains_aggregate(w) {
                        return Err(verr("aggregation is not allowed in MATCH WHERE"));
                    }
                    check_vars(w, &scope, "MATCH WHERE")?;
                }
            }
            Clause::Unwind(u) => {
                check_vars(&u.expr, &scope, "UNWIND")?;
                scope.insert(u.var.clone());
            }
            Clause::With(p) | Clause::Return(p) => {
                let is_with = matches!(clause, Clause::With(_));
                // duplicate output column names are an error
                let cols: Vec<String> = p
                    .items
                    .iter()
                    .zip(&p.aliases)
                    .map(|(e, a)| a.clone().unwrap_or_else(|| expr_string(e)))
                    .collect();
                let mut seen = BTreeSet::new();
                for c in &cols {
                    if !seen.insert(c.clone()) {
                        return Err(verr(format!("duplicate column name `{c}`")));
                    }
                }
                // WITH requires aliases on non-variable expressions
                if is_with {
                    for (e, a) in p.items.iter().zip(&p.aliases) {
                        if a.is_none() && !matches!(e.kind, ExprKind::Var(_)) {
                            return Err(verr("WITH items must be variables or have an alias"));
                        }
                    }
                }
                // projection item vars must be in scope
                for item in &p.items {
                    check_vars(item, &scope, "projection")?;
                }
                // WITH WHERE sees only projected names
                let names: BTreeSet<String> = proj_bind_names(p).into_iter().flatten().collect();
                if let Some(w) = &p.where_ {
                    if contains_aggregate(w) {
                        return Err(verr("aggregation is not allowed in WITH WHERE"));
                    }
                    let mut vs = BTreeSet::new();
                    expr_vars(w, &mut vs);
                    for v in vs {
                        if !names.contains(&v) {
                            return Err(verr(format!("undefined variable `{v}` in WITH WHERE")));
                        }
                    }
                }
                // ORDER BY scope: projected names, vars inside projection
                // items, and anything still bound from earlier clauses
                // (e.g. a WITH variable not re-projected by RETURN).
                let mut item_vars = BTreeSet::new();
                for item in &p.items {
                    expr_vars(item, &mut item_vars);
                }
                let ob_scope: BTreeSet<String> = names
                    .iter()
                    .cloned()
                    .chain(item_vars.iter().cloned())
                    .chain(scope.iter().cloned())
                    .collect();
                for o in &p.order_by {
                    let mut vs = BTreeSet::new();
                    expr_vars(&o.expr, &mut vs);
                    for v in vs {
                        if !ob_scope.contains(&v) {
                            return Err(verr(format!("undefined variable `{v}` in ORDER BY")));
                        }
                    }
                }
                // skip/limit exprs: no vars allowed beyond scope (usually consts)
                for e in [&p.skip, &p.limit].into_iter().flatten() {
                    check_vars(e, &scope, "SKIP/LIMIT")?;
                }
                scope = names;
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// MATCH / OPTIONAL MATCH
// ---------------------------------------------------------------------------

fn exec_match(
    m: &MatchClause,
    table: Vec<Binding>,
    ctx: &mut Ctx<'_>,
) -> Result<Vec<Binding>, ExecError> {
    let mut out = Vec::new();
    for binding in table {
        ctx.tick()?;
        // Sequential AND over comma-separated patterns; `used` is shared.
        let mut states: Vec<(Binding, BTreeSet<EdgeId>)> = vec![(binding.clone(), BTreeSet::new())];
        for pat in &m.patterns {
            let mut next: Vec<(Binding, BTreeSet<EdgeId>)> = Vec::new();
            for (b, used) in states {
                ctx.tick()?;
                match_pattern(pat, b, used, ctx, &mut next)?;
            }
            states = next;
            if states.is_empty() {
                break;
            }
        }
        if states.is_empty() {
            if m.optional {
                out.push(null_extend(m, &binding));
            }
            continue;
        }
        for (b, _used) in states {
            if let Some(w) = &m.where_
                && !truthy(&eval(w, &b, None, ctx)?)?
            {
                continue;
            }
            out.push(b);
        }
    }
    Ok(out)
}

/// For OPTIONAL MATCH with zero matches: keep the incoming binding and bind
/// every pattern variable that was not already bound to Null.
fn null_extend(m: &MatchClause, binding: &Binding) -> Binding {
    let mut b = binding.clone();
    for pat in &m.patterns {
        for part in &pat.parts {
            match part {
                PatternPart::Node(n) => {
                    if let Some(v) = &n.var {
                        b.entry(v.clone()).or_insert(Value::Null);
                    }
                }
                PatternPart::Rel(r) => {
                    if let Some(v) = &r.var {
                        b.entry(v.clone()).or_insert(Value::Null);
                    }
                }
            }
        }
        if let Some(pv) = &pat.path_var {
            b.entry(pv.clone()).or_insert(Value::Null);
        }
    }
    b
}

/// Match one pattern against one incoming (binding, used) pair, pushing all
/// resulting (binding, used) pairs onto `out`.
fn match_pattern(
    pat: &Pattern,
    binding: Binding,
    used: BTreeSet<EdgeId>,
    ctx: &mut Ctx<'_>,
    out: &mut Vec<(Binding, BTreeSet<EdgeId>)>,
) -> Result<(), ExecError> {
    if pat.parts.is_empty() {
        return Err(ExecError::Unsupported("empty pattern".into()));
    }
    let mut states: Vec<PState> = Vec::new();
    match_first_node(pat, binding, used, ctx, &mut states)?;
    // parts[0] is the first node; iterate the rest
    for part in pat.parts.iter().skip(1) {
        let mut next: Vec<PState> = Vec::new();
        for st in &states {
            ctx.tick()?;
            match part {
                PatternPart::Rel(r) => expand_rel(st, r, ctx, &mut next)?,
                PatternPart::Node(n) => bind_trailing_node(st, n, ctx, &mut next)?,
            }
        }
        states = next;
        if states.is_empty() {
            return Ok(());
        }
    }
    for st in states {
        let mut b = st.binding;
        if let Some(pv) = &pat.path_var {
            b.insert(pv.clone(), Value::Path(st.path));
        }
        out.push((b, st.used));
    }
    Ok(())
}

/// parts[0] must be a Node pattern: enumerate candidate start nodes.
fn match_first_node(
    pat: &Pattern,
    binding: Binding,
    used: BTreeSet<EdgeId>,
    ctx: &mut Ctx<'_>,
    out: &mut Vec<PState>,
) -> Result<(), ExecError> {
    let PatternPart::Node(np) = &pat.parts[0] else {
        return Err(ExecError::Unsupported(
            "pattern must start with a node".into(),
        ));
    };
    // If the var is already bound, the only candidate is that node.
    let bound_id = match &np.var {
        Some(v) => match binding.get(v) {
            Some(Value::Node(id)) => Some(*id),
            Some(Value::Null) => return Ok(()), // bound to null: no match
            Some(_) => return Ok(()),
            None => None,
        },
        None => None,
    };
    let graph = ctx.graph;
    let candidates: Vec<NodeId> = match bound_id {
        Some(id) => vec![id],
        None => (0..graph.node_count() as NodeId).collect(),
    };
    for nid in candidates {
        ctx.tick()?;
        let node = match graph.node(nid) {
            Some(n) => n,
            None => continue,
        };
        if !node_matches(node, np, &binding, ctx)? {
            continue;
        }
        let mut b = binding.clone();
        if let Some(v) = &np.var {
            b.insert(v.clone(), Value::Node(nid));
        }
        out.push(PState {
            binding: b,
            used: used.clone(),
            cur: nid,
            path: vec![PathStep {
                edge: None,
                node: nid,
            }],
        });
    }
    Ok(())
}

/// Node pattern predicates: labels (ALL required) and inline props.
fn node_matches(
    node: &gainsay_graph::Node,
    np: &NodePat,
    env: &Binding,
    ctx: &mut Ctx<'_>,
) -> Result<bool, ExecError> {
    for l in &np.labels {
        if !node.labels.contains(l) {
            return Ok(false);
        }
    }
    for (key, expr) in &np.props {
        let expected = eval(expr, env, None, ctx)?;
        let actual = node.props.get(key).cloned().unwrap_or(Value::Null);
        if expected.is_null() {
            // {k: null} matches absent-or-null property
            if !actual.is_null() {
                return Ok(false);
            }
            continue;
        }
        match eval::eq3(&actual, &expected)? {
            Some(true) => {}
            _ => return Ok(false),
        }
    }
    Ok(true)
}

/// Same for edges.
fn edge_matches(
    edge: &gainsay_graph::Edge,
    rp: &RelPat,
    env: &Binding,
    ctx: &mut Ctx<'_>,
) -> Result<bool, ExecError> {
    if !rp.types.is_empty() && !rp.types.iter().any(|t| t == &edge.ty) {
        return Ok(false);
    }
    for (key, expr) in &rp.props {
        let expected = eval(expr, env, None, ctx)?;
        let actual = edge.props.get(key).cloned().unwrap_or(Value::Null);
        if expected.is_null() {
            if !actual.is_null() {
                return Ok(false);
            }
            continue;
        }
        match eval::eq3(&actual, &expected)? {
            Some(true) => {}
            _ => return Ok(false),
        }
    }
    Ok(true)
}

/// A node var already bound must equal the reached node; labels/props still
/// apply. Unbound vars get bound.
fn bind_trailing_node(
    st: &PState,
    np: &NodePat,
    ctx: &mut Ctx<'_>,
    out: &mut Vec<PState>,
) -> Result<(), ExecError> {
    let node = match ctx.graph.node(st.cur) {
        Some(n) => n,
        None => return Ok(()),
    };
    // bound-var check first (cheap)
    if let Some(v) = &np.var {
        match st.binding.get(v) {
            Some(Value::Node(id)) if *id == st.cur => {}
            Some(Value::Null) | Some(_) => return Ok(()),
            None => {}
        }
    }
    if !node_matches(node, np, &st.binding, ctx)? {
        return Ok(());
    }
    let mut b = st.binding.clone();
    if let Some(v) = &np.var {
        b.insert(v.clone(), Value::Node(st.cur));
    }
    out.push(PState {
        binding: b,
        used: st.used.clone(),
        cur: st.cur,
        path: st.path.clone(),
    });
    Ok(())
}

/// Expand a relationship pattern from `st.cur`.
fn expand_rel(
    st: &PState,
    rp: &RelPat,
    ctx: &mut Ctx<'_>,
    out: &mut Vec<PState>,
) -> Result<(), ExecError> {
    let (min, max) = match rp.range {
        None => (1, Some(1)),
        Some((0, None)) => (0, None),       // `*`
        Some((a, None)) => (a, None),       // `*a`
        Some((a, Some(b))) => (a, Some(b)), // `*a..b` or `*..b`
    };
    let max = match max {
        Some(m) => m,
        None => ctx.cfg.max_varlen,
    };
    if min > max {
        return Ok(()); // empty range: no matches
    }
    // Enumerate all paths of length min..=max from st.cur.
    let mut paths: Vec<(Vec<EdgeId>, NodeId)> = Vec::new();
    enum_paths(
        ctx.graph,
        st.cur,
        rp,
        min,
        max,
        &st.used,
        &st.binding,
        ctx,
        &mut Vec::new(),
        &mut paths,
    )?;
    for (edges, end) in paths {
        ctx.tick()?;
        // Rel var value: single edge for length-1 patterns without `*`,
        // list of edges for var-length.
        let rel_val = if rp.range.is_none() {
            Value::Edge(edges[0])
        } else {
            Value::List(edges.iter().map(|e| Value::Edge(*e)).collect())
        };
        // If the rel var was already bound, the path must reproduce it.
        if let Some(v) = &rp.var
            && let Some(bound) = st.binding.get(v)
            && eval::eq3(bound, &rel_val)? != Some(true)
        {
            continue;
        }
        let mut b = st.binding.clone();
        if let Some(v) = &rp.var {
            b.insert(v.clone(), rel_val);
        }
        let mut used = st.used.clone();
        used.extend(edges.iter().copied());
        let mut path = st.path.clone();
        // rebuild path tail: we know `end` and the edge sequence; nodes along
        // the path are recovered by walking edges from st.cur.
        extend_path(ctx.graph, st.cur, &edges, &mut path);
        out.push(PState {
            binding: b,
            used,
            cur: end,
            path,
        });
    }
    Ok(())
}

/// DFS enumeration of rel paths. `edges_acc`/`depth` track the current path.
/// Appends (edge_ids_in_order, end_node) for every path with
/// min <= len <= max.
#[allow(clippy::too_many_arguments)]
fn enum_paths(
    graph: &Graph,
    cur: NodeId,
    rp: &RelPat,
    min: u64,
    max: u64,
    used: &BTreeSet<EdgeId>,
    env: &Binding,
    ctx: &mut Ctx<'_>,
    acc: &mut Vec<EdgeId>,
    out: &mut Vec<(Vec<EdgeId>, NodeId)>,
) -> Result<(), ExecError> {
    ctx.tick()?;
    let depth = acc.len() as u64;
    if depth >= min {
        out.push((acc.clone(), cur));
    }
    if depth >= max {
        return Ok(());
    }
    // candidate edges from `cur` per direction
    let mut cand: BTreeSet<EdgeId> = BTreeSet::new();
    match rp.dir {
        Dir::Out => cand.extend(graph.out_edges(cur).iter().copied()),
        Dir::In => cand.extend(graph.in_edges(cur).iter().copied()),
        Dir::Both => {
            cand.extend(graph.out_edges(cur).iter().copied());
            cand.extend(graph.in_edges(cur).iter().copied());
        }
    }
    for eid in cand {
        ctx.tick()?;
        if used.contains(&eid) || acc.contains(&eid) {
            continue; // clause-level + path-level uniqueness
        }
        let edge = match graph.edge(eid) {
            Some(e) => e,
            None => continue,
        };
        let other = match rp.dir {
            Dir::Out => {
                if edge.src != cur {
                    continue;
                }
                edge.dst
            }
            Dir::In => {
                if edge.dst != cur {
                    continue;
                }
                edge.src
            }
            Dir::Both => {
                if edge.src == cur {
                    edge.dst
                } else if edge.dst == cur {
                    edge.src
                } else {
                    continue;
                }
            }
        };
        if !edge_matches(edge, rp, env, ctx)? {
            continue;
        }
        acc.push(eid);
        enum_paths(graph, other, rp, min, max, used, env, ctx, acc, out)?;
        acc.pop();
    }
    Ok(())
}

/// Append PathSteps for the traversed edges to `path`.
fn extend_path(graph: &Graph, start: NodeId, edges: &[EdgeId], path: &mut Vec<PathStep>) {
    let mut cur = start;
    for &eid in edges {
        if let Some(e) = graph.edge(eid) {
            let next = if e.src == cur { e.dst } else { e.src };
            path.push(PathStep {
                edge: Some(eid),
                node: next,
            });
            cur = next;
        }
    }
}

// ---------------------------------------------------------------------------
// UNWIND
// ---------------------------------------------------------------------------

fn exec_unwind(
    u: &UnwindClause,
    table: Vec<Binding>,
    ctx: &mut Ctx<'_>,
) -> Result<Vec<Binding>, ExecError> {
    let mut out = Vec::new();
    for b in table {
        ctx.tick()?;
        let v = eval(&u.expr, &b, None, ctx)?;
        match v {
            Value::Null => {} // UNWIND null -> zero rows for this binding
            Value::List(items) => {
                for item in items {
                    ctx.tick()?;
                    let mut nb = b.clone();
                    nb.insert(u.var.clone(), item);
                    out.push(nb);
                }
            }
            other => {
                return Err(EvalError::Type(format!(
                    "UNWIND expects a list, got {}",
                    eval::type_name(&other)
                ))
                .into());
            }
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// WITH / RETURN projections
// ---------------------------------------------------------------------------

/// Output of run_projection: (out bindings for WITH chaining, columns, rows,
/// ordered flag).
#[allow(clippy::type_complexity)]
fn run_projection(
    table: Vec<Binding>,
    p: &Projection,
    ctx: &mut Ctx<'_>,
) -> Result<(Vec<Binding>, Vec<String>, Vec<Vec<Value>>, bool), ExecError> {
    let has_agg = p.items.iter().any(contains_aggregate)
        || p.order_by.iter().any(|o| contains_aggregate(&o.expr));

    // Columns: alias or canonical expr text.
    let columns: Vec<String> = p
        .items
        .iter()
        .zip(&p.aliases)
        .map(|(e, a)| a.clone().unwrap_or_else(|| expr_string(e)))
        .collect();

    // name under which each item binds in the output scope (WITH chaining):
    // alias wins; a bare variable keeps its name; anything else is anonymous.
    let bind_names: Vec<Option<String>> = p
        .items
        .iter()
        .zip(&p.aliases)
        .map(|(e, a)| {
            if let Some(al) = a {
                Some(al.clone())
            } else {
                match &e.kind {
                    ExprKind::Var(v) => Some(v.clone()),
                    _ => None,
                }
            }
        })
        .collect();

    // (out_binding, row_values, order_keys)
    let mut triples: Vec<(Binding, Vec<Value>, Vec<(Value, bool)>)> = Vec::new();

    if !has_agg {
        for b in &table {
            ctx.tick()?;
            let mut row = Vec::with_capacity(p.items.len());
            let mut ob = Binding::new();
            for (i, item) in p.items.iter().enumerate() {
                let v = eval(item, b, None, ctx)?;
                row.push(v.clone());
                if let Some(n) = &bind_names[i] {
                    ob.insert(n.clone(), v);
                }
            }
            // ORDER BY scope: input bindings overlaid with projected values
            // (aliases shadow same-named input variables).
            let oenv = overlay_row(b, &bind_names, &row);
            let mut keys = Vec::with_capacity(p.order_by.len());
            for o in &p.order_by {
                let v = eval(&o.expr, &oenv, None, ctx)?;
                keys.push((v, o.desc));
            }
            triples.push((ob, row, keys));
        }
    } else {
        // Grouping keys: maximal non-aggregate subexpressions of projection
        // items. ORDER BY exprs are evaluated post-projection (aliases in
        // scope) and never contribute grouping keys.
        let key_exprs = collect_key_exprs(p);
        let mut group_lists: Vec<Vec<usize>> = Vec::new();
        if key_exprs.is_empty() {
            // Pure aggregation (e.g. RETURN count(*)): one implicit group,
            // which exists even over an empty table.
            group_lists.push((0..table.len()).collect());
        } else if table.is_empty() {
            // Empty input: groups exist only if every key expression is
            // evaluable without row bindings (i.e. constant). Otherwise there
            // are no groups at all.
            let dummy = Binding::new();
            if key_exprs
                .iter()
                .all(|ke| eval(ke, &dummy, None, ctx).is_ok())
            {
                group_lists.push(Vec::new());
            }
        } else {
            let mut groups: BTreeMap<Vec<Value>, Vec<usize>> = BTreeMap::new();
            for (ri, b) in table.iter().enumerate() {
                ctx.tick()?;
                let mut key = Vec::with_capacity(key_exprs.len());
                for ke in &key_exprs {
                    key.push(eval(ke, b, None, ctx)?);
                }
                groups.entry(key).or_default().push(ri);
            }
            group_lists = groups.into_values().collect();
        }
        for row_idxs in &group_lists {
            let rows_owned: Vec<Binding> = row_idxs.iter().map(|&i| table[i].clone()).collect();
            let rep = rows_owned.first().cloned().unwrap_or_default();
            let gctx = GroupCtx { rows: &rows_owned };
            let mut row = Vec::with_capacity(p.items.len());
            let mut ob = Binding::new();
            for (i, item) in p.items.iter().enumerate() {
                let v = eval(item, &rep, Some(&gctx), ctx)?;
                row.push(v.clone());
                if let Some(n) = &bind_names[i] {
                    ob.insert(n.clone(), v);
                }
            }
            let oenv = overlay_row(&rep, &bind_names, &row);
            let mut keys = Vec::with_capacity(p.order_by.len());
            for o in &p.order_by {
                // Aggregates in ORDER BY evaluate over the same group.
                let v = eval(&o.expr, &oenv, Some(&gctx), ctx)?;
                keys.push((v, o.desc));
            }
            triples.push((ob, row, keys));
        }
    }

    // DISTINCT on output rows (before ORDER BY/SKIP/LIMIT).
    if p.distinct {
        let mut seen = BTreeSet::new();
        triples.retain(|(_, row, _)| seen.insert(canonical_row_key(row)));
    }

    // WITH ... WHERE filters on the projected scope.
    if let Some(w) = &p.where_ {
        let mut kept = Vec::new();
        for t in triples {
            if truthy(&eval(w, &t.0, None, ctx)?)? {
                kept.push(t);
            }
        }
        triples = kept;
    }

    // ORDER BY (stable), then SKIP, then LIMIT.
    let ordered = !p.order_by.is_empty();
    if ordered {
        triples.sort_by(|a, b| cmp_order_keys(&a.2, &b.2));
    }
    let skip = match &p.skip {
        Some(e) => {
            let v = eval_int(e, ctx)?;
            if v < 0 {
                return Err(EvalError::Type("SKIP must be non-negative".into()).into());
            }
            Some(v)
        }
        None => None,
    };
    let limit = match &p.limit {
        Some(e) => {
            let v = eval_int(e, ctx)?;
            if v < 0 {
                return Err(EvalError::Type("LIMIT must be non-negative".into()).into());
            }
            Some(v)
        }
        None => None,
    };
    let mut iter = triples.into_iter();
    if let Some(s) = skip {
        for _ in 0..s.max(0) {
            iter.next();
        }
    }
    let triples: Vec<_> = match limit {
        Some(l) => iter.take(l.max(0) as usize).collect(),
        None => iter.collect(),
    };

    let bindings = triples.iter().map(|t| t.0.clone()).collect();
    let rows = triples.into_iter().map(|t| t.1).collect();
    Ok((bindings, columns, rows, ordered))
}

/// Collect maximal non-aggregate subexpressions across items + ORDER BY.
fn collect_key_exprs(p: &Projection) -> Vec<Expr> {
    let mut out = Vec::new();
    for item in &p.items {
        collect_non_agg(item, &mut out);
    }
    out
}

/// If `e` contains an aggregate, recurse to find non-agg maximal parts;
/// otherwise `e` itself is a grouping key.
fn collect_non_agg(e: &Expr, out: &mut Vec<Expr>) {
    if !contains_aggregate(e) {
        out.push(e.clone());
        return;
    }
    match &e.kind {
        // An aggregate call contributes NO grouping keys: its arguments are
        // evaluated per-row inside the group, not as keys.
        ExprKind::Call { name, .. } if is_aggregate_name(name) => {}
        ExprKind::Call { args, .. } => {
            for a in args {
                collect_non_agg(a, out);
            }
        }
        ExprKind::List(xs) => {
            for x in xs {
                collect_non_agg(x, out);
            }
        }
        ExprKind::Prop { base, .. } => collect_non_agg(base, out),
        ExprKind::LabelTest { expr, .. } => collect_non_agg(expr, out),
        ExprKind::Index { base, idx } => {
            collect_non_agg(base, out);
            collect_non_agg(idx, out);
        }
        ExprKind::Unary { expr, .. } => collect_non_agg(expr, out),
        ExprKind::Binary { left, right, .. } => {
            collect_non_agg(left, out);
            collect_non_agg(right, out);
        }
        ExprKind::IsNull { expr, .. } => collect_non_agg(expr, out),
        ExprKind::In { expr, list, .. } => {
            collect_non_agg(expr, out);
            collect_non_agg(list, out);
        }
        ExprKind::StrPred { expr, pattern, .. } => {
            collect_non_agg(expr, out);
            collect_non_agg(pattern, out);
        }
        ExprKind::Case {
            operand,
            whens,
            else_,
        } => {
            if let Some(o) = operand {
                collect_non_agg(o, out);
            }
            for (w, t) in whens {
                collect_non_agg(w, out);
                collect_non_agg(t, out);
            }
            if let Some(el) = else_ {
                collect_non_agg(el, out);
            }
        }
        _ => {}
    }
}

/// Overlay projected names onto a base binding (ORDER BY scope).
fn overlay_row(base: &Binding, bind_names: &[Option<String>], row: &[Value]) -> Binding {
    let mut env = base.clone();
    for (n, v) in bind_names.iter().zip(row.iter()) {
        if let Some(name) = n {
            env.insert(name.clone(), v.clone());
        }
    }
    env
}

fn canonical_row_key(row: &[Value]) -> Vec<Value> {
    row.to_vec()
}

fn eval_int(e: &Expr, ctx: &mut Ctx<'_>) -> Result<i64, ExecError> {
    let v = eval(e, &Binding::new(), None, ctx)?;
    match v {
        Value::Int(i) => Ok(i),
        Value::Float(f) if f.fract() == 0.0 => Ok(f as i64),
        other => Err(EvalError::Type(format!(
            "expected an integer, got {}",
            eval::type_name(&other)
        ))
        .into()),
    }
}

/// Compare two order-key vectors. Each key is (value, desc).
/// Null ordering: NULL is larger than any non-null (ASC -> nulls last).
fn cmp_order_keys(a: &[(Value, bool)], b: &[(Value, bool)]) -> std::cmp::Ordering {
    use std::cmp::Ordering::*;
    for ((va, da), (vb, _)) in a.iter().zip(b.iter()) {
        let ord = cmp_order_value(va, vb);
        let ord = if *da { ord.reverse() } else { ord };
        if ord != Equal {
            return ord;
        }
    }
    Equal
}

fn cmp_order_value(a: &Value, b: &Value) -> std::cmp::Ordering {
    eval::cypher_cmp(a, b)
}
