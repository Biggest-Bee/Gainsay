//! Clause execution: MATCH backtracking, OPTIONAL MATCH, UNWIND, WITH/RETURN
//! projections with aggregation, DISTINCT, ORDER BY, SKIP, LIMIT.
#![forbid(unsafe_code)]

use crate::eval::{
    self, Binding, Ctx, GroupCtx, contains_aggregate, contains_volatile, eval, is_aggregate_name,
    truthy,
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
    if has_write_clauses(query) {
        // Read-only caller: run writes against a scratch clone so RETURN
        // still observes them; mutations are discarded.
        let mut g = graph.clone();
        return execute_mut(query, &mut g, cfg);
    }
    let pre_scopes = validate(query)?;
    let mut rs = run_clauses(query, &pre_scopes, graph, cfg)?;
    for u in &query.unions {
        let rhs = execute(&u.query, graph, cfg)?;
        rs = merge_union(rs, rhs, u.all)?;
    }
    if !query.unions.is_empty() {
        // UNION output order is unspecified
        rs.ordered = false;
    }
    Ok(rs)
}

/// True if the query (or any UNION branch) contains a write clause.
fn has_write_clauses(query: &Query) -> bool {
    query.clauses.iter().any(|c| {
        matches!(
            c,
            Clause::Create(_) | Clause::Merge(_) | Clause::Set(_) | Clause::Delete(_) | Clause::Remove(_) | Clause::Foreach(_)
        )
    }) || query.unions.iter().any(|u| has_write_clauses(&u.query))
}

/// Execute a query, applying write clauses to `graph` in place.
pub fn execute_mut(
    query: &Query,
    graph: &mut Graph,
    cfg: &ExecConfig,
) -> Result<ResultSet, ExecError> {
    execute_inner(query, graph, cfg, true)
}

/// Execute one statement of a setup script: clauses run and mutate `graph`;
/// a trailing RETURN/WITH is allowed but its result is discarded.
pub fn execute_script(query: &Query, graph: &mut Graph, cfg: &ExecConfig) -> Result<(), ExecError> {
    execute_inner(query, graph, cfg, false).map(|_| ())
}

fn execute_inner(
    query: &Query,
    graph: &mut Graph,
    cfg: &ExecConfig,
    require_projection: bool,
) -> Result<ResultSet, ExecError> {
    let pre_scopes = validate(query)?;
    let mut rs = run_clauses_mut(query, &pre_scopes, graph, cfg, require_projection)?;
    for u in &query.unions {
        let rhs = execute_inner(&u.query, graph, cfg, true)?;
        rs = merge_union(rs, rhs, u.all)?;
    }
    if !query.unions.is_empty() {
        rs.ordered = false;
    }
    Ok(rs)
}

/// Execute the clause sequence of one query part (no UNION handling).
fn run_clauses(
    query: &Query,
    pre_scopes: &[BTreeSet<String>],
    graph: &Graph,
    cfg: &ExecConfig,
) -> Result<ResultSet, ExecError> {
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
                let (bindings, _, _, _) = run_projection(table, p, &pre_scopes[i], &mut ctx)?;
                table = bindings;
            }
            Clause::Return(p) => {
                let (_, columns, rows, ordered) =
                    run_projection(table, p, &pre_scopes[i], &mut ctx)?;
                if i + 1 != query.clauses.len() {
                    return Err(ExecError::Unsupported("clauses after RETURN".into()));
                }
                return Ok(ResultSet {
                    columns,
                    rows,
                    ordered,
                });
            }
            // Write clauses are routed through execute_mut; unreachable here.
            Clause::Create(_) | Clause::Merge(_) | Clause::Set(_) | Clause::Delete(_) | Clause::Remove(_) | Clause::Foreach(_) => {
                return Err(ExecError::Unsupported("write clause in read path".into()));
            }
        }
    }
    Err(ExecError::NoProjection)
}

/// Budget/RNG/deadline carried across per-clause contexts in the mutable
/// execution path (write clauses need `&mut Graph`, so a single long-lived
/// `Ctx` cannot borrow it).
struct ExecState {
    steps: u64,
    rng: u64,
    deadline: std::time::Instant,
}

impl ExecState {
    fn new(cfg: &ExecConfig) -> Self {
        Self {
            steps: 0,
            rng: 0x9E37_79B9_7F4A_7C15,
            deadline: std::time::Instant::now() + cfg.timeout,
        }
    }

    fn ctx_for<'a>(&self, graph: &'a Graph, cfg: &'a ExecConfig) -> Ctx<'a> {
        Ctx {
            graph,
            cfg,
            deadline: self.deadline,
            steps: self.steps,
            rng: self.rng,
        }
    }

    fn sync(&mut self, ctx: &Ctx<'_>) {
        self.steps = ctx.steps;
        self.rng = ctx.rng;
    }
}

/// Mutable variant of `run_clauses`: identical read-clause behavior, plus
/// CREATE/MERGE/SET/DELETE. A fresh `Ctx` is created per clause so the graph
/// can be mutably borrowed between clauses.
#[allow(clippy::too_many_lines)]
fn run_clauses_mut(
    query: &Query,
    pre_scopes: &[BTreeSet<String>],
    graph: &mut Graph,
    cfg: &ExecConfig,
    require_projection: bool,
) -> Result<ResultSet, ExecError> {
    let mut st = ExecState::new(cfg);
    let mut table: Vec<Binding> = vec![Binding::new()];

    for (i, clause) in query.clauses.iter().enumerate() {
        match clause {
            Clause::Match(m) => {
                let mut ctx = st.ctx_for(graph, cfg);
                table = exec_match(m, table, &mut ctx)?;
                st.sync(&ctx);
            }
            Clause::Unwind(u) => {
                let mut ctx = st.ctx_for(graph, cfg);
                table = exec_unwind(u, table, &mut ctx)?;
                st.sync(&ctx);
            }
            Clause::With(p) => {
                let mut ctx = st.ctx_for(graph, cfg);
                let (bindings, _, _, _) = run_projection(table, p, &pre_scopes[i], &mut ctx)?;
                table = bindings;
                st.sync(&ctx);
            }
            Clause::Return(p) => {
                let mut ctx = st.ctx_for(graph, cfg);
                let (_, columns, rows, ordered) =
                    run_projection(table, p, &pre_scopes[i], &mut ctx)?;
                st.sync(&ctx);
                if i + 1 != query.clauses.len() {
                    return Err(ExecError::Unsupported("clauses after RETURN".into()));
                }
                return Ok(ResultSet {
                    columns,
                    rows,
                    ordered,
                });
            }
            Clause::Create(c) => {
                table = exec_create(&c.patterns, table, graph, cfg, &mut st)?;
            }
            Clause::Merge(c) => {
                table = exec_merge(&c.patterns, table, graph, cfg, &mut st)?;
            }
            Clause::Set(c) => {
                exec_set(&c.items, &table, graph, cfg, &mut st)?;
            }
            Clause::Delete(c) => {
                exec_delete(&c.exprs, c.detach, &table, graph, cfg, &mut st)?;
            }
            Clause::Remove(c) => {
                exec_remove(&c.items, &table, graph, cfg, &mut st)?;
            }
            Clause::Foreach(c) => {
                exec_foreach(c, &table, graph, cfg, &mut st)?;
            }
        }
    }
    // A query ending in a write clause yields a unit (empty) result.
    let ends_in_write = matches!(
        query.clauses.last(),
        Some(Clause::Create(_) | Clause::Merge(_) | Clause::Set(_) | Clause::Delete(_) | Clause::Remove(_) | Clause::Foreach(_))
    );
    if require_projection && !ends_in_write {
        return Err(ExecError::NoProjection);
    }
    Ok(ResultSet {
        columns: Vec::new(),
        rows: Vec::new(),
        ordered: false,
    })
}

/// Evaluate `EXISTS { subquery }` for one outer row: the subquery sees the
/// outer binding (correlation) plus its own clause-bound variables. Returns
/// true iff the subquery yields at least one row.
pub(crate) fn exists_subquery(
    query: &Query,
    outer: &Binding,
    graph: &Graph,
    cfg: &ExecConfig,
) -> Result<bool, ExecError> {
    let scope: BTreeSet<String> = outer.keys().cloned().collect();
    let pre_scopes = validate_scoped(query, &scope)?;
    for u in &query.unions {
        // union branches are independent queries; validate each lazily below
        let _ = u;
    }
    let mut ctx = Ctx::new(graph, cfg);
    let mut table: Vec<Binding> = vec![outer.clone()];
    for (i, clause) in query.clauses.iter().enumerate() {
        match clause {
            Clause::Match(m) => table = exec_match(m, table, &mut ctx)?,
            Clause::Unwind(u) => table = exec_unwind(u, table, &mut ctx)?,
            Clause::With(p) => {
                let (bindings, _, _, _) =
                    run_projection(table, p, &pre_scopes[i], &mut ctx)?;
                table = bindings;
            }
            Clause::Return(p) => {
                let (_, _, rows, _) = run_projection(table, p, &pre_scopes[i], &mut ctx)?;
                let mut exists = !rows.is_empty();
                // UNION branches: exists iff any branch yields a row
                for u in &query.unions {
                    if exists {
                        break;
                    }
                    exists = exists_subquery(&u.query, outer, graph, cfg)?;
                }
                return Ok(exists);
            }
            Clause::Create(_)
            | Clause::Merge(_)
            | Clause::Set(_)
            | Clause::Delete(_)
            | Clause::Remove(_)
            | Clause::Foreach(_) => {
                return Err(ExecError::Unsupported(
                    "write clause inside EXISTS subquery".into(),
                ));
            }
        }
    }
    // no RETURN: exists iff the clause sequence leaves any row
    let mut exists = !table.is_empty();
    for u in &query.unions {
        if exists {
            break;
        }
        exists = exists_subquery(&u.query, outer, graph, cfg)?;
    }
    Ok(exists)
}

/// Merge two UNION branch result sets. `all` = UNION ALL (keep duplicates).
fn merge_union(mut lhs: ResultSet, rhs: ResultSet, all: bool) -> Result<ResultSet, ExecError> {
    if lhs.columns.len() != rhs.columns.len() {
        return Err(verr("UNION branches must have the same number of columns"));
    }
    if all {
        lhs.rows.extend(rhs.rows);
    } else {
        let mut seen = std::collections::BTreeSet::new();
        for row in lhs.rows.iter().chain(rhs.rows.iter()) {
            seen.insert(row.clone());
        }
        lhs.rows = seen.into_iter().collect();
    }
    Ok(lhs)
}

// ---------------------------------------------------------------------------
// Static validation (compile-time checks per openCypher TCK)
// ---------------------------------------------------------------------------

fn verr(msg: impl Into<String>) -> ExecError {
    ExecError::Eval(EvalError::Type(msg.into()))
}

/// Vars bound by a pattern (path variable, node vars, rel vars).
fn pattern_bound_vars(p: &gainsay_parse::Pattern, out: &mut BTreeSet<String>) {
    if let Some(v) = &p.path_var {
        out.insert(v.clone());
    }
    for part in &p.parts {
        match part {
            gainsay_parse::PatternPart::Node(n) => {
                if let Some(v) = &n.var {
                    out.insert(v.clone());
                }
            }
            gainsay_parse::PatternPart::Rel(r) => {
                if let Some(v) = &r.var {
                    out.insert(v.clone());
                }
            }
        }
    }
}

/// Vars bound by a single clause. FOREACH inner-clause bindings are scoped
/// inside the FOREACH, but including them only weakens static checks -
/// runtime validation remains the backstop.
fn clause_bound_vars(c: &Clause, out: &mut BTreeSet<String>) {
    match c {
        Clause::Match(m) => {
            for p in &m.patterns {
                pattern_bound_vars(p, out);
            }
        }
        Clause::Create(c) => {
            for p in &c.patterns {
                pattern_bound_vars(p, out);
            }
        }
        Clause::Merge(c) => {
            for p in &c.patterns {
                pattern_bound_vars(p, out);
            }
        }
        Clause::Unwind(u) => {
            out.insert(u.var.clone());
        }
        Clause::With(p) | Clause::Return(p) => {
            for n in proj_bind_names(p).into_iter().flatten() {
                out.insert(n);
            }
        }
        Clause::Foreach(f) => {
            out.insert(f.var.clone());
            for ic in &f.clauses {
                clause_bound_vars(ic, out);
            }
        }
        _ => {}
    }
}

/// Free variables of a subquery: vars used in its expressions that are not
/// bound by its own clauses. UNION branches are independent scopes sharing
/// only the enclosing environment.
fn query_free_vars(q: &Query, out: &mut BTreeSet<String>) {
    let mut bound = BTreeSet::new();
    for c in &q.clauses {
        clause_bound_vars(c, &mut bound);
    }
    let mut used = BTreeSet::new();
    for c in &q.clauses {
        crate::eval::for_each_clause_expr(c, &mut |e| expr_vars(e, &mut used));
    }
    for v in used.difference(&bound) {
        out.insert(v.clone());
    }
    for u in &q.unions {
        query_free_vars(&u.query, out);
    }
}

/// All variable names referenced anywhere inside an expression.
fn expr_vars(e: &Expr, out: &mut BTreeSet<String>) {
    let mut bound = BTreeSet::new();
    expr_free_vars(e, &mut bound, out);
}

/// Free variables of `e`: names not bound by an enclosing comprehension.
/// `bound` carries comprehension-local bindings down the tree.
fn expr_free_vars(e: &Expr, bound: &mut BTreeSet<String>, out: &mut BTreeSet<String>) {
    match &e.kind {
        ExprKind::Lit(_) | ExprKind::Param(_) | ExprKind::Star => {}
        ExprKind::Var(v) => {
            if !bound.contains(v) {
                out.insert(v.clone());
            }
        }
        ExprKind::List(xs) => xs.iter().for_each(|x| expr_free_vars(x, bound, out)),
        ExprKind::Map(entries) => {
            for (_, v) in entries {
                expr_free_vars(v, bound, out);
            }
        }
        ExprKind::ListComp {
            var,
            list,
            filter,
            body,
        } => {
            expr_free_vars(list, bound, out);
            bound.insert(var.clone());
            if let Some(f) = filter {
                expr_free_vars(f, bound, out);
            }
            if let Some(b) = body {
                expr_free_vars(b, bound, out);
            }
            bound.remove(var);
        }
        ExprKind::Quantifier {
            var, list, filter, ..
        } => {
            expr_free_vars(list, bound, out);
            bound.insert(var.clone());
            if let Some(f) = filter {
                expr_free_vars(f, bound, out);
            }
            bound.remove(var);
        }
        ExprKind::PatternPred { pattern } => {
            // Pattern predicates may not introduce unbound variables (TCK
            // Pattern1): every named var must already be in scope, so they
            // are all free variables here. Prop exprs see the same scope.
            for part in &pattern.parts {
                match part {
                    PatternPart::Node(n) => {
                        if let Some(v) = &n.var
                            && !bound.contains(v)
                        {
                            out.insert(v.clone());
                        }
                        for (_, pe) in &n.props {
                            expr_free_vars(pe, bound, out);
                        }
                    }
                    PatternPart::Rel(r) => {
                        if let Some(v) = &r.var
                            && !bound.contains(v)
                        {
                            out.insert(v.clone());
                        }
                        for (_, pe) in &r.props {
                            expr_free_vars(pe, bound, out);
                        }
                    }
                }
            }
        }
        ExprKind::PatternComp { pattern, body } => {
            // pattern prop exprs see the outer env plus earlier-bound
            // pattern vars; approximate by collecting them as free with
            // current bindings, then bind all pattern vars for the body.
            for part in &pattern.parts {
                match part {
                    PatternPart::Node(n) => {
                        for (_, pe) in &n.props {
                            expr_free_vars(pe, bound, out);
                        }
                    }
                    PatternPart::Rel(r) => {
                        for (_, pe) in &r.props {
                            expr_free_vars(pe, bound, out);
                        }
                    }
                }
            }
            let mut added = Vec::new();
            for part in &pattern.parts {
                match part {
                    PatternPart::Node(n) => {
                        if let Some(v) = &n.var {
                            added.push(v.clone());
                        }
                    }
                    PatternPart::Rel(r) => {
                        if let Some(v) = &r.var {
                            added.push(v.clone());
                        }
                    }
                }
            }
            if let Some(pv) = &pattern.path_var {
                added.push(pv.clone());
            }
            for v in &added {
                bound.insert(v.clone());
            }
            expr_free_vars(body, bound, out);
            for v in &added {
                bound.remove(v);
            }
        }
        ExprKind::Prop { base, .. } | ExprKind::LabelTest { expr: base, .. } => {
            expr_free_vars(base, bound, out)
        }
        ExprKind::Index { base, idx } => {
            expr_free_vars(base, bound, out);
            expr_free_vars(idx, bound, out);
        }
        ExprKind::Slice { base, lower, upper } => {
            expr_free_vars(base, bound, out);
            if let Some(l) = lower {
                expr_free_vars(l, bound, out);
            }
            if let Some(u) = upper {
                expr_free_vars(u, bound, out);
            }
        }
        ExprKind::Unary { expr, .. } => expr_free_vars(expr, bound, out),
        ExprKind::Binary { left, right, .. } => {
            expr_free_vars(left, bound, out);
            expr_free_vars(right, bound, out);
        }
        ExprKind::IsNull { expr, .. } => expr_free_vars(expr, bound, out),
        ExprKind::In { expr, list, .. } => {
            expr_free_vars(expr, bound, out);
            expr_free_vars(list, bound, out);
        }
        ExprKind::StrPred { expr, pattern, .. } => {
            expr_free_vars(expr, bound, out);
            expr_free_vars(pattern, bound, out);
        }
        ExprKind::Case {
            operand,
            whens,
            else_,
        } => {
            if let Some(o) = operand {
                expr_free_vars(o, bound, out);
            }
            for (w, t) in whens {
                expr_free_vars(w, bound, out);
                expr_free_vars(t, bound, out);
            }
            if let Some(el) = else_ {
                expr_free_vars(el, bound, out);
            }
        }
        ExprKind::Call { args, .. } => args.iter().for_each(|a| expr_free_vars(a, bound, out)),
        ExprKind::ExistsSub { query } => {
            // Vars the subquery references from the enclosing scope.
            let mut sub_free = BTreeSet::new();
            query_free_vars(query, &mut sub_free);
            for v in sub_free {
                if !bound.contains(&v) {
                    out.insert(v);
                }
            }
        }
    }
}

/// All aggregate call sub-expressions within `e`.
fn agg_calls(e: &Expr, out: &mut Vec<Expr>) {
    if let ExprKind::Call { name, args, .. } = &e.kind {
        if is_aggregate_name(name) {
            out.push(e.clone());
        }
        for a in args {
            agg_calls(a, out);
        }
        return;
    }
    let mut tmp = Vec::new();
    collect_child_exprs(e, &mut |c| tmp.push(c.clone()));
    for c in tmp {
        agg_calls(&c, out);
    }
}

/// Maximal non-aggregate sub-expressions (vars, property accesses, indexes)
/// occurring outside aggregate-call arguments.
fn outer_atoms(e: &Expr, inside: bool, out: &mut Vec<Expr>) {
    match &e.kind {
        ExprKind::Lit(_) => {}
        ExprKind::Var(_) | ExprKind::Prop { .. } | ExprKind::Index { .. } if !inside => {
            out.push(e.clone());
        }
        ExprKind::Call { name, args, .. } => {
            let inner = inside || is_aggregate_name(name);
            for a in args {
                outer_atoms(a, inner, out);
            }
        }
        // Comprehension filter/body evaluate per-element in an inner scope:
        // their vars are not grouping atoms. Only the `list` expression and
        // pattern property exprs live in the outer (aggregating) context.
        ExprKind::ListComp { list, .. } => outer_atoms(list, inside, out),
        // quantifier filter is an inner per-element scope, like a comp body
        ExprKind::Quantifier { list, .. } => outer_atoms(list, inside, out),
        ExprKind::PatternPred { pattern } => {
            for part in &pattern.parts {
                match part {
                    PatternPart::Node(n) => {
                        for (_, pe) in &n.props {
                            outer_atoms(pe, inside, out);
                        }
                    }
                    PatternPart::Rel(r) => {
                        for (_, pe) in &r.props {
                            outer_atoms(pe, inside, out);
                        }
                    }
                }
            }
        }
        ExprKind::PatternComp { pattern, .. } => {
            for part in &pattern.parts {
                match part {
                    PatternPart::Node(n) => {
                        for (_, pe) in &n.props {
                            outer_atoms(pe, inside, out);
                        }
                    }
                    PatternPart::Rel(r) => {
                        for (_, pe) in &r.props {
                            outer_atoms(pe, inside, out);
                        }
                    }
                }
            }
        }
        _ => {
            // recurse into children with the same flag
            let mut tmp = Vec::new();
            collect_child_exprs(e, &mut |c| tmp.push(c.clone()));
            for c in tmp {
                outer_atoms(&c, inside, out);
            }
        }
    }
}

fn collect_child_exprs<'a>(e: &'a Expr, f: &mut impl FnMut(&'a Expr)) {
    match &e.kind {
        ExprKind::List(xs) => {
            for x in xs {
                f(x);
            }
        }
        ExprKind::Prop { base, .. } | ExprKind::LabelTest { expr: base, .. } => f(base),
        ExprKind::Index { base, idx } => {
            f(base);
            f(idx);
        }
        ExprKind::Slice { base, lower, upper } => {
            f(base);
            if let Some(l) = lower {
                f(l);
            }
            if let Some(u) = upper {
                f(u);
            }
        }
        ExprKind::Unary { expr, .. } => f(expr),
        ExprKind::Binary { left, right, .. } => {
            f(left);
            f(right);
        }
        ExprKind::IsNull { expr, .. } => f(expr),
        ExprKind::In { expr, list, .. } => {
            f(expr);
            f(list);
        }
        ExprKind::StrPred { expr, pattern, .. } => {
            f(expr);
            f(pattern);
        }
        ExprKind::Case {
            operand,
            whens,
            else_,
        } => {
            if let Some(o) = operand {
                f(o);
            }
            for (w, t) in whens {
                f(w);
                f(t);
            }
            if let Some(el) = else_ {
                f(el);
            }
        }
        ExprKind::Call { args, .. } => {
            for a in args {
                f(a);
            }
        }
        ExprKind::ListComp {
            list, filter, body, ..
        } => {
            f(list);
            if let Some(fl) = filter {
                f(fl);
            }
            if let Some(b) = body {
                f(b);
            }
        }
        ExprKind::PatternComp { pattern, body } => {
            for part in &pattern.parts {
                match part {
                    PatternPart::Node(n) => {
                        for (_, pe) in &n.props {
                            f(pe);
                        }
                    }
                    PatternPart::Rel(r) => {
                        for (_, pe) in &r.props {
                            f(pe);
                        }
                    }
                }
            }
            f(body);
        }
        ExprKind::Quantifier { list, filter, .. } => {
            f(list);
            if let Some(fl) = filter {
                f(fl);
            }
        }
        ExprKind::PatternPred { pattern } => {
            for part in &pattern.parts {
                match part {
                    PatternPart::Node(n) => {
                        for (_, pe) in &n.props {
                            f(pe);
                        }
                    }
                    PatternPart::Rel(r) => {
                        for (_, pe) in &r.props {
                            f(pe);
                        }
                    }
                }
            }
        }
        // EXISTS subqueries are self-contained scopes: their clauses are not
        // child expressions of the outer expression tree.
        ExprKind::ExistsSub { .. } => {}
        ExprKind::Lit(_) | ExprKind::Var(_) | ExprKind::Param(_) | ExprKind::Star => {}
        ExprKind::Map(entries) => {
            for (_, v) in entries {
                f(v);
            }
        }
    }
}

/// Vars occurring INSIDE aggregate-call arguments.
fn inner_agg_vars(e: &Expr, inside: bool, out: &mut BTreeSet<String>) {
    match &e.kind {
        ExprKind::Lit(_) => {}
        ExprKind::Var(v) => {
            if inside {
                out.insert(v.clone());
            }
        }
        ExprKind::Call { name, args, .. } => {
            let inner = inside || is_aggregate_name(name);
            for a in args {
                inner_agg_vars(a, inner, out);
            }
        }
        _ => {
            let mut tmp = Vec::new();
            collect_child_exprs(e, &mut |c| tmp.push(c.clone()));
            for c in tmp {
                inner_agg_vars(&c, inside, out);
            }
        }
    }
}

/// Root variable of a property/index access chain, if any.
fn root_var(e: &Expr) -> Option<String> {
    match &e.kind {
        ExprKind::Var(v) => Some(v.clone()),
        ExprKind::Prop { base, .. }
        | ExprKind::Index { base, .. }
        | ExprKind::Slice { base, .. } => root_var(base),
        ExprKind::LabelTest { expr, .. } => root_var(expr),
        _ => None,
    }
}

/// An expression containing an aggregate is ambiguous (TCK
/// AmbiguousAggregationExpression) unless every non-aggregate atom is a
/// grouping key: a projected column name, a non-aggregated sibling item,
/// or a property access on a bare-variable grouping item.
fn check_agg_grouping(
    e: &Expr,
    items: &[Expr],
    proj_names: &BTreeSet<String>,
) -> Result<(), ExecError> {
    if !contains_aggregate(e) {
        return Ok(());
    }
    let mut atoms = Vec::new();
    outer_atoms(e, false, &mut atoms);
    for atom in &atoms {
        let ok = match &atom.kind {
            ExprKind::Var(v) => proj_names.contains(v),
            _ => {
                items
                    .iter()
                    .any(|it| !contains_aggregate(it) && expr_string(it) == expr_string(atom))
                    || root_var(atom).is_some_and(|rv| {
                        items.iter().any(|it| {
                            !contains_aggregate(it)
                                && matches!(&it.kind, ExprKind::Var(v) if *v == rv)
                        })
                    })
            }
        };
        if !ok {
            return Err(verr("ambiguous aggregation expression"));
        }
    }
    Ok(())
}

/// Does `e` contain a pattern predicate anywhere (including inside
/// comprehensions)?
fn has_pattern_pred(e: &Expr) -> bool {
    if matches!(e.kind, ExprKind::PatternPred { .. }) {
        return true;
    }
    let mut found = false;
    collect_child_exprs(e, &mut |c| {
        if !found {
            found = has_pattern_pred(c);
        }
    });
    found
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

/// Validate a clause inside a FOREACH body. Only updating clauses are
/// allowed (the parser enforces this); vars bound by CREATE/MERGE remain
/// visible to subsequent body clauses via the threaded scope.
fn validate_inner_clause(
    clause: &Clause,
    scope: &mut BTreeSet<String>,
    kinds: &mut BTreeMap<String, VarKind>,
) -> Result<(), ExecError> {
    match clause {
        Clause::Create(c) => {
            for pat in &c.patterns {
                validate_pattern_vars(pat, scope, kinds)?;
            }
        }
        Clause::Merge(c) => {
            for pat in &c.patterns {
                validate_pattern_vars(pat, scope, kinds)?;
            }
        }
        Clause::Set(c) => {
            for it in &c.items {
                let var = set_target_var(&it.target)?;
                if !scope.contains(&var) {
                    return Err(verr(format!("undefined variable `{var}` in SET")));
                }
                if let Some(k) = kinds.get(&var)
                    && matches!(
                        k,
                        VarKind::List | VarKind::Map | VarKind::Scalar | VarKind::Path
                    )
                {
                    return Err(verr(format!("cannot set property on `{var}`")));
                }
                if contains_aggregate(&it.value) {
                    return Err(verr("aggregation is not allowed in SET"));
                }
                check_vars(&it.value, scope, "SET")?;
            }
        }
        Clause::Delete(c) => {
            for e in &c.exprs {
                if contains_aggregate(e) {
                    return Err(verr("aggregation is not allowed in DELETE"));
                }
                check_vars(e, scope, "DELETE")?;
            }
        }
        Clause::Remove(c) => {
            for e in &c.items {
                if contains_aggregate(e) {
                    return Err(verr("aggregation is not allowed in REMOVE"));
                }
                check_vars(e, scope, "REMOVE")?;
            }
        }
        Clause::Foreach(f) => {
            if contains_aggregate(&f.list) {
                return Err(verr("aggregation is not allowed in FOREACH"));
            }
            check_vars(&f.list, scope, "FOREACH")?;
            if scope.contains(&f.var) {
                return Err(verr(format!(
                    "variable `{}` already declared",
                    f.var
                )));
            }
            let saved_scope = scope.clone();
            let saved_kinds = kinds.clone();
            scope.insert(f.var.clone());
            kinds.insert(f.var.clone(), VarKind::Other);
            for ic in &f.clauses {
                validate_inner_clause(ic, scope, kinds)?;
            }
            // nested loop vars don't leak into the rest of this body
            *scope = saved_scope;
            *kinds = saved_kinds;
        }
        other => {
            return Err(verr(format!(
                "clause `{}` is not allowed inside FOREACH",
                clause_kind_name(other)
            )))
        }
    }
    Ok(())
}

fn clause_kind_name(c: &Clause) -> &'static str {
    match c {
        Clause::Match(_) => "MATCH",
        Clause::With(_) => "WITH",
        Clause::Return(_) => "RETURN",
        Clause::Unwind(_) => "UNWIND",
        Clause::Create(_) => "CREATE",
        Clause::Merge(_) => "MERGE",
        Clause::Set(_) => "SET",
        Clause::Delete(_) => "DELETE",
        Clause::Remove(_) => "REMOVE",
        Clause::Foreach(_) => "FOREACH",
    }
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

/// Rough type of a bound variable, for VariableTypeConflict checks.
#[derive(Clone, Copy, PartialEq, Eq)]
enum VarKind {
    Node,
    Edge,
    Path,
    List,
    Map,
    Scalar,
    Other,
}

/// Validates the query and returns the variable scope in effect *before*
/// each clause (used to expand `*` projections).
fn validate(query: &Query) -> Result<Vec<BTreeSet<String>>, ExecError> {
    validate_scoped(query, &BTreeSet::new())
}

/// `validate` with an initial scope - used for correlated EXISTS subqueries
/// where outer variables are visible inside.
fn validate_scoped(
    query: &Query,
    init_scope: &BTreeSet<String>,
) -> Result<Vec<BTreeSet<String>>, ExecError> {
    let mut scope: BTreeSet<String> = init_scope.clone();
    let mut kinds: BTreeMap<String, VarKind> = BTreeMap::new();
    let mut pre_scopes: Vec<BTreeSet<String>> = Vec::with_capacity(query.clauses.len());
    for clause in &query.clauses {
        pre_scopes.push(scope.clone());
        match clause {
            Clause::Match(m) => {
                for pat in &m.patterns {
                    validate_pattern_vars(pat, &mut scope, &mut kinds)?;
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
                kinds.insert(u.var.clone(), VarKind::Other);
            }
            Clause::Create(c) => {
                for pat in &c.patterns {
                    validate_pattern_vars(pat, &mut scope, &mut kinds)?;
                }
            }
            Clause::Merge(c) => {
                for pat in &c.patterns {
                    validate_pattern_vars(pat, &mut scope, &mut kinds)?;
                }
            }
            Clause::Set(c) => {
                for it in &c.items {
                    let var = set_target_var(&it.target)?;
                    if !scope.contains(&var) {
                        return Err(verr(format!("undefined variable `{var}` in SET")));
                    }
                    if let Some(k) = kinds.get(&var)
                        && matches!(
                            k,
                            VarKind::List | VarKind::Map | VarKind::Scalar | VarKind::Path
                        )
                    {
                        return Err(verr(format!("cannot set property on `{var}`")));
                    }
                    if contains_aggregate(&it.value) {
                        return Err(verr("aggregation is not allowed in SET"));
                    }
                    check_vars(&it.value, &scope, "SET")?;
                }
            }
            Clause::Delete(c) => {
                for e in &c.exprs {
                    if contains_aggregate(e) {
                        return Err(verr("aggregation is not allowed in DELETE"));
                    }
                    check_vars(e, &scope, "DELETE")?;
                }
            }
            Clause::Remove(c) => {
                for e in &c.items {
                    if contains_aggregate(e) {
                        return Err(verr("aggregation is not allowed in REMOVE"));
                    }
                    check_vars(e, &scope, "REMOVE")?;
                }
            }
            Clause::Foreach(f) => {
                if contains_aggregate(&f.list) {
                    return Err(verr("aggregation is not allowed in FOREACH"));
                }
                check_vars(&f.list, &scope, "FOREACH")?;
                if scope.contains(&f.var) {
                    return Err(verr(format!(
                        "variable `{}` already declared",
                        f.var
                    )));
                }
                // loop var and body-bound vars are visible only inside the body
                let mut inner_scope = scope.clone();
                let mut inner_kinds = kinds.clone();
                inner_scope.insert(f.var.clone());
                inner_kinds.insert(f.var.clone(), VarKind::Other);
                for ic in &f.clauses {
                    validate_inner_clause(ic, &mut inner_scope, &mut inner_kinds)?;
                }
            }
            Clause::With(p) | Clause::Return(p) => {
                let is_with = matches!(clause, Clause::With(_));
                // duplicate output column names are an error; `*` expands
                // to the incoming scope's variable names
                let has_star = p.items.iter().any(|e| matches!(e.kind, ExprKind::Star));
                let cols: Vec<String> = p
                    .items
                    .iter()
                    .zip(&p.aliases)
                    .flat_map(|(e, a)| {
                        if matches!(e.kind, ExprKind::Star) {
                            scope.iter().cloned().collect()
                        } else {
                            vec![a.clone().unwrap_or_else(|| expr_string(e))]
                        }
                    })
                    .collect();
                let mut seen = BTreeSet::new();
                for c in &cols {
                    if !seen.insert(c.clone()) {
                        return Err(verr(format!("duplicate column name `{c}`")));
                    }
                }
                // `*` with nothing in scope is NoVariablesInScope
                if has_star && scope.is_empty() {
                    return Err(verr("no variables in scope for *"));
                }
                // WITH requires aliases on non-variable expressions
                if is_with {
                    for (e, a) in p.items.iter().zip(&p.aliases) {
                        if a.is_none() && !matches!(e.kind, ExprKind::Var(_) | ExprKind::Star) {
                            return Err(verr("WITH items must be variables or have an alias"));
                        }
                    }
                }
                // projection item vars must be in scope; pattern predicates
                // are only legal in WHERE clauses (TCK Pattern1 [22],[23])
                let proj_names: BTreeSet<String> = proj_bind_names(p)
                    .into_iter()
                    .flatten()
                    .chain(if has_star {
                        scope.iter().cloned().collect::<Vec<_>>()
                    } else {
                        Vec::new()
                    })
                    .collect();
                for item in &p.items {
                    if has_pattern_pred(item) {
                        return Err(verr("pattern predicate not allowed in projection"));
                    }
                    check_vars(item, &scope, "projection")?;
                    check_agg_grouping(item, &p.items, &proj_names)?;
                    // aggregate arguments must be deterministic
                    // (TCK: count(rand()) -> NonConstantExpression)
                    let mut calls = Vec::new();
                    agg_calls(item, &mut calls);
                    for c in &calls {
                        if let ExprKind::Call { args, .. } = &c.kind {
                            for a in args {
                                if contains_volatile(a) {
                                    return Err(verr("non-constant expression in aggregation"));
                                }
                            }
                        }
                    }
                }
                // WITH WHERE sees incoming scope plus projected names
                // (unprojected pre-WITH vars remain visible, TCK WithWhere1).
                let names: BTreeSet<String> = proj_bind_names(p)
                    .into_iter()
                    .flatten()
                    .chain(if has_star {
                        scope.iter().cloned().collect::<Vec<_>>()
                    } else {
                        Vec::new()
                    })
                    .collect();
                if let Some(w) = &p.where_ {
                    if contains_aggregate(w) {
                        return Err(verr("aggregation is not allowed in WITH WHERE"));
                    }
                    let wscope: BTreeSet<String> = scope.union(&names).cloned().collect();
                    check_vars(w, &wscope, "WITH WHERE")?;
                }
                // ORDER BY scope: WITH sees only its projected names;
                // RETURN additionally sees pre-projection vars, except
                // under DISTINCT where only projected columns remain.
                let mut item_vars = BTreeSet::new();
                for item in &p.items {
                    expr_vars(item, &mut item_vars);
                }
                let ob_scope: BTreeSet<String> = if p.distinct {
                    names.iter().cloned().collect()
                } else {
                    names
                        .iter()
                        .cloned()
                        .chain(item_vars.iter().cloned())
                        .chain(scope.iter().cloned())
                        .collect()
                };
                for o in &p.order_by {
                    if contains_aggregate(&o.expr) {
                        // every aggregate call must match a projected item
                        let mut calls = Vec::new();
                        agg_calls(&o.expr, &mut calls);
                        for c in &calls {
                            if !p.items.iter().any(|it| expr_string(it) == expr_string(c)) {
                                return Err(verr(if is_with {
                                    "undefined variable in ORDER BY".to_string()
                                } else {
                                    "aggregation is not allowed in RETURN ORDER BY".to_string()
                                }));
                            }
                        }
                        check_agg_grouping(&o.expr, &p.items, &names)?;
                        // vars inside aggregate args resolve against entity
                        // vars bound before this clause.
                        let mut inner = BTreeSet::new();
                        inner_agg_vars(&o.expr, false, &mut inner);
                        for v in &inner {
                            let ok = scope.contains(v)
                                && kinds.get(v).is_some_and(|k| {
                                    matches!(k, VarKind::Node | VarKind::Edge | VarKind::Path)
                                });
                            if !ok {
                                return Err(verr(format!("undefined variable `{v}` in ORDER BY")));
                            }
                        }
                    } else {
                        // Under DISTINCT an ORDER BY expression is also legal
                        // when it is literally a projected item (TCK
                        // WithOrderBy2 [24]: `ORDER BY a.name` where the WITH
                        // projected `a.name AS name`).
                        let is_projected_item = p.distinct
                            && p.items.iter().any(|it| {
                                !contains_aggregate(it) && expr_string(it) == expr_string(&o.expr)
                            });
                        if !is_projected_item {
                            let mut vs = BTreeSet::new();
                            expr_vars(&o.expr, &mut vs);
                            for v in vs {
                                if !ob_scope.contains(&v) {
                                    return Err(verr(format!(
                                        "undefined variable `{v}` in ORDER BY"
                                    )));
                                }
                            }
                        }
                    }
                }
                // skip/limit exprs: no vars allowed beyond scope (usually consts)
                for e in [&p.skip, &p.limit].into_iter().flatten() {
                    check_vars(e, &scope, "SKIP/LIMIT")?;
                }
                // downstream scope = projected names; a bare `Var` item keeps
                // its entity kind, everything else becomes Other (or List).
                let old_kinds = std::mem::take(&mut kinds);
                kinds = BTreeMap::new();
                // `*` re-binds every incoming variable with its old kind
                if has_star {
                    for v in &scope {
                        kinds.insert(
                            v.clone(),
                            old_kinds.get(v).copied().unwrap_or(VarKind::Other),
                        );
                    }
                }
                for (item, bn) in p.items.iter().zip(proj_bind_names(p).iter()) {
                    if matches!(item.kind, ExprKind::Star) {
                        continue;
                    }
                    let Some(nm) = bn else { continue };
                    let k = match &item.kind {
                        ExprKind::Var(v) => old_kinds.get(v).copied().unwrap_or(VarKind::Other),
                        ExprKind::List(_)
                        | ExprKind::ListComp { .. }
                        | ExprKind::PatternComp { .. } => VarKind::List,
                        ExprKind::Map(_) => VarKind::Map,
                        ExprKind::Quantifier { .. }
                        | ExprKind::PatternPred { .. }
                        | ExprKind::Param(_) => VarKind::Scalar,
                        ExprKind::Lit(Value::Null) => VarKind::Other,
                        ExprKind::Lit(_) => VarKind::Scalar,
                        _ => VarKind::Other,
                    };
                    kinds.insert(nm.clone(), k);
                }
                scope = names;
            }
        }
    }
    // UNION parts are independent queries; the whole chain must use one
    // connector kind and identical column names (TCK Union1/2/3).
    let mut chain_cols: Vec<Vec<String>> = Vec::new();
    let mut chain_alls: Vec<bool> = Vec::new();
    collect_union_chain(query, &pre_scopes, &mut chain_cols, &mut chain_alls)?;
    if !chain_alls.is_empty() && chain_alls.iter().any(|a| *a != chain_alls[0]) {
        return Err(verr("cannot mix UNION and UNION ALL"));
    }
    if chain_cols.windows(2).any(|w| w[0] != w[1]) {
        return Err(verr("different columns in union"));
    }
    Ok(pre_scopes)
}

/// Bind/check all variables introduced by one pattern (shared by MATCH,
/// CREATE and MERGE validation).
fn validate_pattern_vars(
    pat: &Pattern,
    scope: &mut BTreeSet<String>,
    kinds: &mut BTreeMap<String, VarKind>,
) -> Result<(), ExecError> {
    // pass 1: bind all vars + check rel uniqueness
    if let Some(pv) = &pat.path_var {
        // VariableAlreadyBound: a path var name must be fresh
        // in the whole query scope and within this clause.
        if scope.contains(pv) {
            return Err(verr(format!("variable `{pv}` is already bound")));
        }
        scope.insert(pv.clone());
        kinds.insert(pv.clone(), VarKind::Path);
    }
    let mut rel_vars = BTreeSet::new();
    for part in &pat.parts {
        match part {
            PatternPart::Node(n) => {
                if let Some(v) = &n.var {
                    match kinds.get(v) {
                        None | Some(VarKind::Node) | Some(VarKind::Other) => {
                            kinds.insert(v.clone(), VarKind::Node);
                        }
                        Some(_) => {
                            return Err(verr(format!(
                                "variable `{v}` used as a node but bound to a different type"
                            )));
                        }
                    }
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
                    // `[rs*]` accepts a list of relationships
                    let ok = match kinds.get(v) {
                        None | Some(VarKind::Edge) | Some(VarKind::Other) => true,
                        Some(VarKind::List) => r.range.is_some(),
                        Some(_) => false,
                    };
                    if !ok {
                        return Err(verr(format!(
                            "variable `{v}` used as a relationship but bound to a different type"
                        )));
                    }
                    kinds.insert(v.clone(), VarKind::Edge);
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
            check_vars(e, scope, "pattern property")?;
        }
    }
    Ok(())
}

/// Extract the entity variable from a SET target (`n` or `n.prop`).
fn set_target_var(target: &Expr) -> Result<String, ExecError> {
    match &target.kind {
        ExprKind::Var(v) => Ok(v.clone()),
        ExprKind::Prop { base, .. } => match &base.kind {
            ExprKind::Var(v) => Ok(v.clone()),
            _ => Err(verr("SET target must be a variable or property")),
        },
        _ => Err(verr("SET target must be a variable or property")),
    }
}

/// Column names produced by a query's final projection. `*` expands against
/// the scope in effect before that clause.
fn query_columns(q: &Query, pre_scopes: &[BTreeSet<String>]) -> Vec<String> {
    let Some(last) = q.clauses.last() else {
        return Vec::new();
    };
    let (p, idx) = match last {
        Clause::With(p) | Clause::Return(p) => (p, q.clauses.len() - 1),
        _ => return Vec::new(),
    };
    let scope = &pre_scopes[idx];
    let mut cols = Vec::new();
    for (e, a) in p.items.iter().zip(&p.aliases) {
        if matches!(e.kind, ExprKind::Star) {
            cols.extend(scope.iter().cloned());
        } else {
            cols.push(a.clone().unwrap_or_else(|| expr_string(e)));
        }
    }
    cols
}

/// Walk the UNION spine collecting each part's column names and connector.
fn collect_union_chain(
    q: &Query,
    pre_scopes: &[BTreeSet<String>],
    cols: &mut Vec<Vec<String>>,
    alls: &mut Vec<bool>,
) -> Result<(), ExecError> {
    cols.push(query_columns(q, pre_scopes));
    for u in &q.unions {
        alls.push(u.all);
        let sub_pre = validate(&u.query)?;
        collect_union_chain(&u.query, &sub_pre, cols, alls)?;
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
        let mut kept = 0usize;
        for (b, _used) in states {
            if let Some(w) = &m.where_
                && !truthy(&eval(w, &b, None, ctx)?)?
            {
                continue;
            }
            kept += 1;
            out.push(b);
        }
        // OPTIONAL MATCH: WHERE is part of the pattern - if it eliminates
        // every match, the incoming row survives null-extended.
        if kept == 0 && m.optional {
            // remove the states we may have partially pushed? none were pushed
            // since kept==0 means all were `continue`d - but `out` got none.
            out.push(null_extend(m, &binding));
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
pub(crate) fn match_pattern(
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
    // Deleted (tombstoned) nodes never match, whether reached by scan or via
    // an already-bound variable.
    if let Some(id) = bound_id
        && graph.is_node_deleted(id)
    {
        return Ok(());
    }
    let candidates: Vec<NodeId> = match bound_id {
        Some(id) => vec![id],
        None => (0..graph.node_count() as NodeId)
            .filter(|id| !graph.is_node_deleted(*id))
            .collect(),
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
        if graph.is_edge_deleted(eid) {
            continue; // tombstoned by DELETE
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
        if graph.is_node_deleted(other) {
            continue;
        }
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
    scope: &BTreeSet<String>,
    ctx: &mut Ctx<'_>,
) -> Result<(Vec<Binding>, Vec<String>, Vec<Vec<Value>>, bool), ExecError> {
    // Expand `*` items into one Var per in-scope variable.
    let mut expanded;
    let p = if p.items.iter().any(|e| matches!(e.kind, ExprKind::Star)) {
        let mut items = Vec::new();
        let mut aliases = Vec::new();
        for (e, a) in p.items.iter().zip(&p.aliases) {
            if matches!(e.kind, ExprKind::Star) {
                for v in scope {
                    items.push(Expr::new(ExprKind::Var(v.clone()), e.span));
                    aliases.push(None);
                }
            } else {
                items.push(e.clone());
                aliases.push(a.clone());
            }
        }
        expanded = p.clone();
        expanded.items = items;
        expanded.aliases = aliases;
        &expanded
    } else {
        p
    };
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

    // (out_binding, row_values, order_keys, src_binding)
    // src_binding is the incoming row (non-aggregating) or group rep
    // (aggregating); WITH ... WHERE evaluates against it overlaid with the
    // projected values so unprojected incoming vars stay visible.
    let mut triples: Vec<(Binding, Vec<Value>, Vec<(Value, bool)>, Binding)> = Vec::new();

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
            triples.push((ob, row, keys, b.clone()));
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
            triples.push((ob, row, keys, rep.clone()));
        }
    }

    // DISTINCT on output rows (before ORDER BY/SKIP/LIMIT).
    if p.distinct {
        let mut seen = BTreeSet::new();
        triples.retain(|(_, row, _, _)| seen.insert(canonical_row_key(row)));
    }

    // WITH ... WHERE: incoming bindings overlaid with projected values.
    if let Some(w) = &p.where_ {
        let mut kept = Vec::new();
        for t in triples {
            let wenv = overlay_row(&t.3, &bind_names, &t.1);
            if truthy(&eval(w, &wenv, None, ctx)?)? {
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
        ExprKind::Slice { base, lower, upper } => {
            collect_non_agg(base, out);
            if let Some(l) = lower {
                collect_non_agg(l, out);
            }
            if let Some(u) = upper {
                collect_non_agg(u, out);
            }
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

// ---------------------------------------------------------------------------
// Write clauses: CREATE / MERGE / SET / DELETE
// ---------------------------------------------------------------------------

/// A node referenced by a write pattern: either an existing graph node or a
/// slot in the row's pending creations.
#[derive(Clone, Copy)]
enum NodeRef {
    Exist(NodeId),
    New(usize),
}

#[derive(Clone, Copy)]
enum EdgeRef {
    Exist(EdgeId),
    New(usize),
}

#[derive(Clone, Copy)]
struct PathStepRef {
    edge: Option<EdgeRef>,
    node: NodeRef,
}

enum BindTarget {
    Node(NodeRef),
    Edge(EdgeRef),
    Path(Vec<PathStepRef>),
}

struct NewNodeSpec {
    labels: BTreeSet<String>,
    props: BTreeMap<String, Value>,
}

struct NodePatch {
    node: NodeRef,
    labels: BTreeSet<String>,
    props: BTreeMap<String, Value>,
}

struct NewEdgeSpec {
    src: NodeRef,
    dst: NodeRef,
    ty: String,
    props: BTreeMap<String, Value>,
}

struct EdgePatch {
    edge: EdgeRef,
    props: BTreeMap<String, Value>,
}

/// Everything one row's write clause will do, resolved while the graph is
/// still borrowed immutably.
struct RowPlan {
    new_nodes: Vec<NewNodeSpec>,
    node_patches: Vec<NodePatch>,
    new_edges: Vec<NewEdgeSpec>,
    edge_patches: Vec<EdgePatch>,
    binds: Vec<(String, BindTarget)>,
}

impl RowPlan {
    fn new() -> Self {
        Self {
            new_nodes: Vec::new(),
            node_patches: Vec::new(),
            new_edges: Vec::new(),
            edge_patches: Vec::new(),
            binds: Vec::new(),
        }
    }
}

/// Evaluate a pattern's inline property map; null values are dropped
/// (Neo4j does not store null properties).
fn eval_prop_map(
    props: &[(String, Expr)],
    env: &Binding,
    ctx: &mut Ctx<'_>,
) -> Result<BTreeMap<String, Value>, ExecError> {
    let mut out = BTreeMap::new();
    for (k, e) in props {
        ctx.tick()?;
        let v = eval(e, env, None, ctx)?;
        if !v.is_null() {
            out.insert(k.clone(), v);
        }
    }
    Ok(out)
}

/// Look up a variable bound earlier in the same write clause's plan
/// (e.g. the second `a` in `CREATE (a)-[:T]->(a)`).
fn plan_node_ref(plan: &RowPlan, var: &str) -> Option<NodeRef> {
    plan.binds.iter().rev().find_map(|(v, t)| {
        if v == var {
            match t {
                BindTarget::Node(r) => Some(*r),
                _ => None,
            }
        } else {
            None
        }
    })
}

fn plan_edge_ref(plan: &RowPlan, var: &str) -> Option<EdgeRef> {
    plan.binds.iter().rev().find_map(|(v, t)| {
        if v == var {
            match t {
                BindTarget::Edge(r) => Some(*r),
                _ => None,
            }
        } else {
            None
        }
    })
}

/// Resolve one node pattern part to a NodeRef, recording creations/patches.
fn resolve_node(
    np: &NodePat,
    env: &Binding,
    plan: &mut RowPlan,
    ctx: &mut Ctx<'_>,
) -> Result<NodeRef, ExecError> {
    let props = eval_prop_map(&np.props, env, ctx)?;
    let labels: BTreeSet<String> = np.labels.iter().cloned().collect();
    if let Some(v) = &np.var {
        // Same-clause reuse: `CREATE (a)-[:T]->(a)` refers to the node
        // created for the first `a`.
        if let Some(r) = plan_node_ref(plan, v) {
            if !labels.is_empty() || !props.is_empty() {
                plan.node_patches.push(NodePatch {
                    node: r,
                    labels,
                    props,
                });
            }
            return Ok(r);
        }
    }
    // Bound variable: reuse the existing entity (CREATE/MERGE semantics).
    if let Some(v) = &np.var
        && let Some(val) = env.get(v)
    {
        match val {
            Value::Node(id) => {
                if !labels.is_empty() || !props.is_empty() {
                    plan.node_patches.push(NodePatch {
                        node: NodeRef::Exist(*id),
                        labels,
                        props,
                    });
                }
                return Ok(NodeRef::Exist(*id));
            }
            Value::Null => {} // null behaves like unbound: create fresh
            other => {
                return Err(verr(format!(
                    "expected a node, got {}",
                    eval::type_name(other)
                )));
            }
        }
    }
    let nref = NodeRef::New(plan.new_nodes.len());
    plan.new_nodes.push(NewNodeSpec { labels, props });
    if let Some(v) = &np.var {
        plan.binds.push((v.clone(), BindTarget::Node(nref)));
    }
    Ok(nref)
}

/// Resolve one relationship pattern part between already-resolved endpoint
/// node refs.
fn resolve_rel(
    rp: &RelPat,
    left: NodeRef,
    right: NodeRef,
    env: &Binding,
    plan: &mut RowPlan,
    ctx: &mut Ctx<'_>,
) -> Result<EdgeRef, ExecError> {
    if rp.dir == Dir::Both {
        return Err(ExecError::Unsupported(
            "undirected relationships cannot be created".into(),
        ));
    }
    if rp.types.len() > 1 {
        return Err(ExecError::Unsupported(
            "multiple relationship types in CREATE/MERGE".into(),
        ));
    }
    let ty = rp.types.first().cloned().unwrap_or_default();
    let props = eval_prop_map(&rp.props, env, ctx)?;
    let (src, dst) = match rp.dir {
        Dir::Out => (left, right),
        Dir::In => (right, left),
        Dir::Both => unreachable!(),
    };
    if let Some(v) = &rp.var
        && let Some(r) = plan_edge_ref(plan, v)
    {
        if !props.is_empty() {
            plan.edge_patches.push(EdgePatch { edge: r, props });
        }
        return Ok(r);
    }
    if let Some(v) = &rp.var
        && let Some(val) = env.get(v)
    {
        match val {
            Value::Edge(id) => {
                if !props.is_empty() {
                    plan.edge_patches.push(EdgePatch {
                        edge: EdgeRef::Exist(*id),
                        props,
                    });
                }
                return Ok(EdgeRef::Exist(*id));
            }
            Value::Null => {}
            other => {
                return Err(verr(format!(
                    "expected a relationship, got {}",
                    eval::type_name(other)
                )));
            }
        }
    }
    let eref = EdgeRef::New(plan.new_edges.len());
    plan.new_edges.push(NewEdgeSpec {
        src,
        dst,
        ty,
        props,
    });
    if let Some(v) = &rp.var {
        plan.binds.push((v.clone(), BindTarget::Edge(eref)));
    }
    Ok(eref)
}

fn resolve_pattern(
    pat: &Pattern,
    env: &Binding,
    plan: &mut RowPlan,
    ctx: &mut Ctx<'_>,
) -> Result<(), ExecError> {
    if pat.parts.is_empty() {
        return Err(ExecError::Unsupported("empty pattern".into()));
    }
    let PatternPart::Node(np0) = &pat.parts[0] else {
        return Err(ExecError::Unsupported(
            "pattern must start with a node".into(),
        ));
    };
    let mut nrefs = vec![resolve_node(np0, env, plan, ctx)?];
    let mut erefs: Vec<EdgeRef> = Vec::new();
    let mut i = 1;
    while i < pat.parts.len() {
        ctx.tick()?;
        let (PatternPart::Rel(rp), PatternPart::Node(np)) = (&pat.parts[i], &pat.parts[i + 1])
        else {
            return Err(ExecError::Unsupported("malformed pattern".into()));
        };
        nrefs.push(resolve_node(np, env, plan, ctx)?);
        erefs.push(resolve_rel(
            rp,
            nrefs[nrefs.len() - 2],
            nrefs[nrefs.len() - 1],
            env,
            plan,
            ctx,
        )?);
        i += 2;
    }
    if let Some(pv) = &pat.path_var {
        let mut steps = vec![PathStepRef {
            edge: None,
            node: nrefs[0],
        }];
        for (j, er) in erefs.iter().enumerate() {
            steps.push(PathStepRef {
                edge: Some(*er),
                node: nrefs[j + 1],
            });
        }
        plan.binds.push((pv.clone(), BindTarget::Path(steps)));
    }
    Ok(())
}

/// Apply a resolved plan to the graph; returns (var, value) bindings to merge
/// into the row.
fn apply_plan(plan: RowPlan, graph: &mut Graph) -> Vec<(String, Value)> {
    // nodes first so edge endpoints resolve
    let mut node_ids: Vec<NodeId> = Vec::with_capacity(plan.new_nodes.len());
    for n in &plan.new_nodes {
        node_ids.push(graph.add_node(n.labels.clone(), n.props.clone()));
    }
    let nresolve = |r: NodeRef| -> NodeId {
        match r {
            NodeRef::Exist(id) => id,
            NodeRef::New(i) => node_ids[i],
        }
    };
    for p in &plan.node_patches {
        let id = nresolve(p.node);
        if let Some(node) = graph.nodes.get_mut(id as usize) {
            node.labels.extend(p.labels.iter().cloned());
            for (k, v) in &p.props {
                node.props.insert(k.clone(), v.clone());
            }
        }
    }
    let mut edge_ids: Vec<EdgeId> = Vec::with_capacity(plan.new_edges.len());
    for e in &plan.new_edges {
        edge_ids.push(graph.add_edge(
            nresolve(e.src),
            nresolve(e.dst),
            e.ty.clone(),
            e.props.clone(),
        ));
    }
    let eresolve = |r: EdgeRef| -> EdgeId {
        match r {
            EdgeRef::Exist(id) => id,
            EdgeRef::New(i) => edge_ids[i],
        }
    };
    for p in &plan.edge_patches {
        let id = eresolve(p.edge);
        if let Some(edge) = graph.edges.get_mut(id as usize) {
            for (k, v) in &p.props {
                edge.props.insert(k.clone(), v.clone());
            }
        }
    }
    plan.binds
        .into_iter()
        .map(|(v, t)| {
            let val = match t {
                BindTarget::Node(r) => Value::Node(nresolve(r)),
                BindTarget::Edge(r) => Value::Edge(eresolve(r)),
                BindTarget::Path(steps) => Value::Path(
                    steps
                        .into_iter()
                        .map(|s| PathStep {
                            edge: s.edge.map(eresolve),
                            node: nresolve(s.node),
                        })
                        .collect(),
                ),
            };
            (v, val)
        })
        .collect()
}

/// CREATE: every row produces exactly one output row (bindings extended).
/// Patterns apply sequentially so later patterns can reference entities
/// created by earlier ones (`CREATE (a {x:1}), (b {y: a.x})`).
fn exec_create(
    patterns: &[Pattern],
    table: Vec<Binding>,
    graph: &mut Graph,
    cfg: &ExecConfig,
    st: &mut ExecState,
) -> Result<Vec<Binding>, ExecError> {
    let mut out = Vec::with_capacity(table.len());
    for row in table {
        let mut cur = row;
        for pat in patterns {
            let plan = {
                let mut ctx = st.ctx_for(graph, cfg);
                let mut plan = RowPlan::new();
                resolve_pattern(pat, &cur, &mut plan, &mut ctx)?;
                st.sync(&ctx);
                plan
            };
            for (v, val) in apply_plan(plan, graph) {
                cur.insert(v, val);
            }
        }
        out.push(cur);
    }
    Ok(out)
}

/// MERGE: per row and per pattern, all matches are kept (MERGE behaves like
/// MATCH when the pattern matches); only zero matches trigger creation.
fn exec_merge(
    patterns: &[Pattern],
    table: Vec<Binding>,
    graph: &mut Graph,
    cfg: &ExecConfig,
    st: &mut ExecState,
) -> Result<Vec<Binding>, ExecError> {
    let mut out = Vec::with_capacity(table.len());
    for row in table {
        let mut rows = vec![row];
        for pat in patterns {
            let mut next: Vec<Binding> = Vec::new();
            for cur in rows {
                let mut matches = Vec::new();
                {
                    let mut ctx = st.ctx_for(graph, cfg);
                    match_pattern(pat, cur.clone(), BTreeSet::new(), &mut ctx, &mut matches)?;
                    st.sync(&ctx);
                }
                if matches.is_empty() {
                    // no match: create the pattern's unbound entities
                    let plan = {
                        let mut ctx = st.ctx_for(graph, cfg);
                        let mut plan = RowPlan::new();
                        resolve_pattern(pat, &cur, &mut plan, &mut ctx)?;
                        st.sync(&ctx);
                        plan
                    };
                    let mut b = cur;
                    for (v, val) in apply_plan(plan, graph) {
                        b.insert(v, val);
                    }
                    next.push(b);
                } else {
                    next.extend(matches.into_iter().map(|(b, _)| b));
                }
            }
            rows = next;
        }
        out.extend(rows);
    }
    Ok(out)
}

/// One resolved SET mutation against a concrete entity id.
enum SetMutation {
    /// `SET n = map` / `SET n += map`: whole-map replace or merge.
    Entity {
        node: Option<NodeId>,
        edge: Option<EdgeId>,
        merge: bool,
        map: BTreeMap<String, Value>,
    },
    /// `SET n.k = v` / `SET n.k += v`.
    Prop {
        node: Option<NodeId>,
        edge: Option<EdgeId>,
        key: String,
        add_eq: bool,
        value: Value,
    },
}

impl SetMutation {
    fn entity(&self) -> (Option<NodeId>, Option<EdgeId>) {
        match self {
            SetMutation::Entity { node, edge, .. } | SetMutation::Prop { node, edge, .. } => {
                (*node, *edge)
            }
        }
    }
}

/// Resolve a SET item against one row binding into concrete mutations.
fn resolve_set_item(
    item: &SetItem,
    env: &Binding,
    ctx: &mut Ctx<'_>,
) -> Result<Vec<SetMutation>, ExecError> {
    let var = set_target_var(&item.target)?;
    let val = env.get(&var).cloned().unwrap_or(Value::Null);
    let (node, edge) = match val {
        Value::Node(id) => (Some(id), None),
        Value::Edge(id) => (None, Some(id)),
        Value::Null => return Ok(Vec::new()), // SET on null is a no-op
        other => {
            return Err(verr(format!(
                "cannot set property on {}",
                eval::type_name(&other)
            )));
        }
    };
    let value = eval(&item.value, env, None, ctx)?;
    // prop-level target?
    if let ExprKind::Prop { key, .. } = &item.target.kind {
        return Ok(vec![SetMutation::Prop {
            node,
            edge,
            key: key.clone(),
            add_eq: item.op == SetOp::AddEq,
            value,
        }]);
    }
    // entity-level: value must be a map
    let Value::Map(map) = value else {
        return Err(verr(format!(
            "SET on an entity requires a map, got {}",
            eval::type_name(&value)
        )));
    };
    Ok(vec![SetMutation::Entity {
        node,
        edge,
        merge: item.op == SetOp::AddEq,
        map,
    }])
}

fn apply_set_mutation(m: &SetMutation, graph: &mut Graph) -> Result<(), ExecError> {
    let props = match m.entity() {
        (Some(id), None) => graph
            .nodes
            .get_mut(id as usize)
            .map(|n| &mut n.props)
            .ok_or_else(|| verr("unknown node"))?,
        (None, Some(id)) => graph
            .edges
            .get_mut(id as usize)
            .map(|e| &mut e.props)
            .ok_or_else(|| verr("unknown edge"))?,
        _ => return Err(verr("invalid SET target")),
    };
    match m {
        SetMutation::Entity { merge, map, .. } => {
            if !*merge {
                props.clear();
            }
            for (k, v) in map {
                if v.is_null() {
                    props.remove(k);
                } else {
                    props.insert(k.clone(), v.clone());
                }
            }
        }
        SetMutation::Prop {
            key, add_eq, value, ..
        } => {
            if *add_eq {
                // `+=` on a property: lists concatenate, numbers add.
                let cur = props.get(key).cloned().unwrap_or(Value::Null);
                let merged = match (&cur, value) {
                    (Value::List(a), Value::List(b)) => {
                        let mut l = a.clone();
                        l.extend(b.iter().cloned());
                        Value::List(l)
                    }
                    (Value::Int(a), Value::Int(b)) => {
                        Value::Int(a.checked_add(*b).ok_or(EvalError::Overflow)?)
                    }
                    (Value::Float(a), Value::Float(b)) => Value::Float(a + b),
                    (Value::Int(a), Value::Float(b)) => Value::Float(*a as f64 + b),
                    (Value::Float(a), Value::Int(b)) => Value::Float(a + *b as f64),
                    _ => {
                        return Err(verr(format!(
                            "cannot apply += to {} and {}",
                            eval::type_name(&cur),
                            eval::type_name(value)
                        )));
                    }
                };
                props.insert(key.clone(), merged);
            } else if value.is_null() {
                props.remove(key); // SET prop = null removes it
            } else {
                props.insert(key.clone(), value.clone());
            }
        }
    }
    Ok(())
}

fn exec_set(
    items: &[SetItem],
    table: &[Binding],
    graph: &mut Graph,
    cfg: &ExecConfig,
    st: &mut ExecState,
) -> Result<(), ExecError> {
    for b in table {
        for item in items {
            let muts = {
                let mut ctx = st.ctx_for(graph, cfg);
                let r = resolve_set_item(item, b, &mut ctx)?;
                st.sync(&ctx);
                r
            };
            for m in &muts {
                apply_set_mutation(m, graph)?;
            }
        }
    }
    Ok(())
}

/// One delete action resolved against a concrete value.
enum DeleteAction {
    Node { id: NodeId, detach: bool },
    Edge { id: EdgeId },
}

fn resolve_delete_value(
    v: &Value,
    detach: bool,
    graph: &Graph,
) -> Result<Option<DeleteAction>, ExecError> {
    match v {
        Value::Node(id) => {
            if graph.is_node_deleted(*id) {
                return Ok(None);
            }
            if !detach && !graph.live_incident_edges(*id).is_empty() {
                return Err(verr(format!(
                    "node {} still has relationships; use DETACH DELETE",
                    id
                )));
            }
            Ok(Some(DeleteAction::Node { id: *id, detach }))
        }
        Value::Edge(id) => {
            if graph.is_edge_deleted(*id) {
                Ok(None)
            } else {
                Ok(Some(DeleteAction::Edge { id: *id }))
            }
        }
        Value::Null => Ok(None),
        other => Err(verr(format!("cannot delete {}", eval::type_name(other)))),
    }
}

fn exec_delete(
    exprs: &[Expr],
    detach: bool,
    table: &[Binding],
    graph: &mut Graph,
    cfg: &ExecConfig,
    st: &mut ExecState,
) -> Result<(), ExecError> {
    for b in table {
        for e in exprs {
            let v = {
                let mut ctx = st.ctx_for(graph, cfg);
                let r = eval(e, b, None, &mut ctx)?;
                st.sync(&ctx);
                r
            };
            if let Some(action) = resolve_delete_value(&v, detach, graph)? {
                match action {
                    DeleteAction::Node { id, detach } => {
                        if detach {
                            graph.mark_node_deleted_detach(id);
                        } else {
                            graph.mark_node_deleted(id);
                        }
                    }
                    DeleteAction::Edge { id } => graph.mark_edge_deleted(id),
                }
            }
        }
    }
    Ok(())
}

/// `REMOVE n.prop` deletes a property; `REMOVE n:Label` deletes labels.
/// Items are guaranteed Prop/LabelTest by the parser.
fn exec_remove(
    items: &[Expr],
    table: &[Binding],
    graph: &mut Graph,
    cfg: &ExecConfig,
    st: &mut ExecState,
) -> Result<(), ExecError> {
    for b in table {
        for item in items {
            match &item.kind {
                ExprKind::Prop { base, key } => {
                    let v = {
                        let mut ctx = st.ctx_for(graph, cfg);
                        let r = eval(base, b, None, &mut ctx)?;
                        st.sync(&ctx);
                        r
                    };
                    let props = match v {
                        Value::Node(id) => {
                            if graph.is_node_deleted(id) {
                                continue;
                            }
                            &mut graph
                                .nodes
                                .get_mut(id as usize)
                                .ok_or_else(|| verr("unknown node"))?
                                .props
                        }
                        Value::Edge(id) => {
                            if graph.is_edge_deleted(id) {
                                continue;
                            }
                            &mut graph
                                .edges
                                .get_mut(id as usize)
                                .ok_or_else(|| verr("unknown edge"))?
                                .props
                        }
                        Value::Null => continue, // REMOVE on null is a no-op
                        other => {
                            return Err(verr(format!(
                                "cannot remove property on {}",
                                eval::type_name(&other)
                            )));
                        }
                    };
                    props.remove(key);
                }
                ExprKind::LabelTest { expr, labels } => {
                    let v = {
                        let mut ctx = st.ctx_for(graph, cfg);
                        let r = eval(expr, b, None, &mut ctx)?;
                        st.sync(&ctx);
                        r
                    };
                    match v {
                        Value::Node(id) => {
                            if graph.is_node_deleted(id) {
                                continue;
                            }
                            let node = graph
                                .nodes
                                .get_mut(id as usize)
                                .ok_or_else(|| verr("unknown node"))?;
                            for l in labels {
                                node.labels.remove(l);
                            }
                        }
                        Value::Null => continue,
                        other => {
                            return Err(verr(format!(
                                "cannot remove label on {}",
                                eval::type_name(&other)
                            )));
                        }
                    }
                }
                _ => unreachable!("parser rejects non-prop/label REMOVE items"),
            }
        }
    }
    Ok(())
}

/// `FOREACH var IN list | updatingClause+`: for each row, evaluate the list
/// and run the body once per element with `var` bound. Body clauses see the
/// outer row plus `var`; bindings produced inside the body (e.g. by CREATE)
/// are threaded through subsequent body clauses but discarded afterwards.
fn exec_foreach(
    f: &gainsay_parse::ForeachClause,
    table: &[Binding],
    graph: &mut Graph,
    cfg: &ExecConfig,
    st: &mut ExecState,
) -> Result<(), ExecError> {
    for b in table {
        let list = {
            let mut ctx = st.ctx_for(graph, cfg);
            let r = eval(&f.list, b, None, &mut ctx)?;
            st.sync(&ctx);
            r
        };
        let items = match list {
            Value::Null => continue, // FOREACH over null is a no-op
            Value::List(xs) => xs,
            other => {
                return Err(verr(format!(
                    "FOREACH requires a list, got {}",
                    eval::type_name(&other)
                )));
            }
        };
        for item in items {
            let mut itable: Vec<Binding> = vec![{
                let mut row = b.clone();
                row.insert(f.var.clone(), item);
                row
            }];
            for ic in &f.clauses {
                match ic {
                    Clause::Create(c) => {
                        itable = exec_create(&c.patterns, itable, graph, cfg, st)?;
                    }
                    Clause::Merge(c) => {
                        itable = exec_merge(&c.patterns, itable, graph, cfg, st)?;
                    }
                    Clause::Set(c) => {
                        exec_set(&c.items, &itable, graph, cfg, st)?;
                    }
                    Clause::Delete(c) => {
                        exec_delete(&c.exprs, c.detach, &itable, graph, cfg, st)?;
                    }
                    Clause::Remove(c) => {
                        exec_remove(&c.items, &itable, graph, cfg, st)?;
                    }
                    Clause::Foreach(nested) => {
                        exec_foreach(nested, &itable, graph, cfg, st)?;
                    }
                    _ => unreachable!("validate_inner_clause rejects non-write clauses"),
                }
            }
        }
    }
    Ok(())
}
