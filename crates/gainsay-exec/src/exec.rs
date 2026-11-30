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
    let mut bound = BTreeSet::new();
    expr_free_vars(e, &mut bound, out);
}

/// Free variables of `e`: names not bound by an enclosing comprehension.
/// `bound` carries comprehension-local bindings down the tree.
fn expr_free_vars(e: &Expr, bound: &mut BTreeSet<String>, out: &mut BTreeSet<String>) {
    match &e.kind {
        ExprKind::Lit(_) => {}
        ExprKind::Var(v) => {
            if !bound.contains(v) {
                out.insert(v.clone());
            }
        }
        ExprKind::List(xs) => xs.iter().for_each(|x| expr_free_vars(x, bound, out)),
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
        ExprKind::Lit(_) | ExprKind::Var(_) => {}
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
        ExprKind::Prop { base, .. } | ExprKind::Index { base, .. } => root_var(base),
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
    Scalar,
    Other,
}

fn validate(query: &Query) -> Result<(), ExecError> {
    let mut scope: BTreeSet<String> = BTreeSet::new();
    let mut kinds: BTreeMap<String, VarKind> = BTreeMap::new();
    for clause in &query.clauses {
        match clause {
            Clause::Match(m) => {
                for pat in &m.patterns {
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
                kinds.insert(u.var.clone(), VarKind::Other);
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
                // projection item vars must be in scope; pattern predicates
                // are only legal in WHERE clauses (TCK Pattern1 [22],[23])
                let proj_names: BTreeSet<String> =
                    proj_bind_names(p).into_iter().flatten().collect();
                for item in &p.items {
                    if has_pattern_pred(item) {
                        return Err(verr("pattern predicate not allowed in projection"));
                    }
                    check_vars(item, &scope, "projection")?;
                    check_agg_grouping(item, &p.items, &proj_names)?;
                }
                // WITH WHERE sees incoming scope plus projected names
                // (unprojected pre-WITH vars remain visible, TCK WithWhere1).
                let names: BTreeSet<String> = proj_bind_names(p).into_iter().flatten().collect();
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
                        let mut vs = BTreeSet::new();
                        expr_vars(&o.expr, &mut vs);
                        for v in vs {
                            if !ob_scope.contains(&v) {
                                return Err(verr(format!("undefined variable `{v}` in ORDER BY")));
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
                for (item, bn) in p.items.iter().zip(proj_bind_names(p).iter()) {
                    let Some(nm) = bn else { continue };
                    let k = match &item.kind {
                        ExprKind::Var(v) => old_kinds.get(v).copied().unwrap_or(VarKind::Other),
                        ExprKind::List(_)
                        | ExprKind::ListComp { .. }
                        | ExprKind::PatternComp { .. } => VarKind::List,
                        ExprKind::Quantifier { .. } | ExprKind::PatternPred { .. } => {
                            VarKind::Scalar
                        }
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
