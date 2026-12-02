//! Expression evaluation with three-valued logic.
//!
//! Comparisons involving NULL yield NULL. AND/OR/XOR/NOT follow Kleene logic.
//! Type errors, division by zero and overflow are typed `EvalError`s - they are
//! results, not panics.
#![forbid(unsafe_code)]

use crate::ExecConfig;
use gainsay_graph::{Graph, Value};
use gainsay_parse::*;
use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

/// A row of variable bindings.
pub type Binding = BTreeMap<String, Value>;

/// Aggregation context: present when evaluating inside a projection that has
/// grouping. `rows` are the bindings of the current group; the representative
/// binding for non-aggregate leaves is `rep`.
pub struct GroupCtx<'a> {
    pub rows: &'a [Binding],
}

/// Evaluation context shared across a query execution.
pub struct Ctx<'a> {
    pub graph: &'a Graph,
    pub cfg: &'a ExecConfig,
    pub deadline: Instant,
    pub steps: u64,
    /// xorshift64* state for rand(); fixed seed keeps runs reproducible.
    pub rng: u64,
}

impl<'a> Ctx<'a> {
    pub fn new(graph: &'a Graph, cfg: &'a ExecConfig) -> Self {
        Self {
            graph,
            cfg,
            deadline: Instant::now() + cfg.timeout,
            steps: 0,
            rng: 0x9E37_79B9_7F4A_7C15,
        }
    }

    /// next pseudo-random u64 in (0, 2^64)
    fn next_rand(&mut self) -> u64 {
        let mut x = self.rng;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.rng = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// rand() in [0, 1)
    fn rand_f64(&mut self) -> f64 {
        // 53 bits of mantissa precision
        (self.next_rand() >> 11) as f64 / (1u64 << 53) as f64
    }

    /// Count one step; check budget and (periodically) the deadline.
    #[inline]
    pub fn tick(&mut self) -> Result<(), EvalError> {
        self.steps += 1;
        if self.steps > self.cfg.step_budget {
            return Err(EvalError::BudgetExceeded);
        }
        if self.steps & 0xFFF == 0 && Instant::now() > self.deadline {
            return Err(EvalError::Timeout);
        }
        Ok(())
    }
}

/// Evaluation failure. Always typed; never a panic.
#[derive(Clone, Debug, thiserror::Error)]
pub enum EvalError {
    #[error("type error: {0}")]
    Type(String),
    #[error("division by zero")]
    DivByZero,
    #[error("integer overflow")]
    Overflow,
    #[error("unbound variable `{0}`")]
    UnboundVar(String),
    #[error("expected a list, got {0}")]
    NotAList(String),
    #[error("aggregate function `{0}` used outside a projection")]
    AggregateOutsideProjection(String),
    #[error("aggregate function `{0}` not supported")]
    UnsupportedAggregate(String),
    #[error("function `{0}` not supported")]
    UnsupportedFunction(String),
    #[error("step budget exceeded")]
    BudgetExceeded,
    #[error("timeout exceeded")]
    Timeout,
    #[error("{0}")]
    Other(String),
}

/// Truthiness for WHERE: true keeps the row, false/null drop it.
/// Non-boolean, non-null values are a type error.
pub fn truthy(v: &Value) -> Result<bool, EvalError> {
    match v {
        Value::Bool(b) => Ok(*b),
        Value::Null => Ok(false),
        other => Err(EvalError::Type(format!(
            "WHERE expects a boolean, got {}",
            type_name(other)
        ))),
    }
}

pub fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Int(_) | Value::Float(_) => "number",
        Value::Str(_) => "string",
        Value::List(_) => "list",
        Value::Map(_) => "map",
        Value::Temporal(t) => match t {
            gainsay_graph::Temporal::Date { .. } => "date",
            gainsay_graph::Temporal::Time { .. } => "time",
            gainsay_graph::Temporal::LocalTime { .. } => "local time",
            gainsay_graph::Temporal::LocalDateTime { .. } => "local datetime",
            gainsay_graph::Temporal::DateTime { .. } => "datetime",
            gainsay_graph::Temporal::Duration { .. } => "duration",
        },
        Value::Node(_) => "node",
        Value::Edge(_) => "relationship",
        Value::Path(_) => "path",
        Value::Point(_) => "point",
    }
}

/// Three-valued equality used by `=`, prop matching and IN.
/// Returns Ok(None) for NULL result.
pub fn eq3(a: &Value, b: &Value) -> Result<Option<bool>, EvalError> {
    use Value::*;
    if a.is_null() || b.is_null() {
        return Ok(None);
    }
    Ok(Some(match (a, b) {
        (Int(x), Int(y)) => x == y,
        (Int(x), Float(y)) | (Float(y), Int(x)) => (*x as f64) == *y,
        (Float(x), Float(y)) => x == y,
        (Bool(x), Bool(y)) => x == y,
        (Str(x), Str(y)) => x == y,
        (List(x), List(y)) => {
            if x.len() != y.len() {
                return Ok(Some(false));
            }
            let mut saw_null = false;
            for (xi, yi) in x.iter().zip(y.iter()) {
                match eq3(xi, yi)? {
                    Some(true) => {}
                    Some(false) => return Ok(Some(false)),
                    None => saw_null = true,
                }
            }
            if saw_null {
                return Ok(None);
            }
            return Ok(Some(true));
        }
        (Map(x), Map(y)) => {
            // key sets must match exactly (null values don't hide extra keys)
            if x.len() != y.len() || x.keys().ne(y.keys()) {
                return Ok(Some(false));
            }
            let mut saw_null = false;
            for (k, xv) in x {
                match eq3(xv, &y[k])? {
                    Some(true) => {}
                    Some(false) => return Ok(Some(false)),
                    None => saw_null = true,
                }
            }
            if saw_null {
                return Ok(None);
            }
            return Ok(Some(true));
        }
        (Temporal(x), Temporal(y)) => x == y,
        (Node(x), Node(y)) => x == y,
        (Edge(x), Edge(y)) => x == y,
        (Path(x), Path(y)) => x == y,
        (Value::Point(x), Value::Point(y)) => x == y,
        _ => false, // different types are never equal (no error)
    }))
}

/// Numeric value as f64 for mixed comparisons.
fn as_f64(v: &Value) -> Option<f64> {
    match v {
        Value::Int(i) => Some(*i as f64),
        Value::Float(f) => Some(*f),
        _ => None,
    }
}

/// Cypher total order per openCypher TCK:
/// node < edge < list < path < string < bool < number (NaN greatest) < null.
/// Lists compare element-wise; a proper prefix sorts first. Used by ORDER BY
/// and min()/max() aggregates.
pub fn cypher_cmp(a: &Value, b: &Value) -> std::cmp::Ordering {
    use std::cmp::Ordering::*;
    fn rank(v: &Value) -> u8 {
        match v {
            Value::Map(_) => 0,
            Value::Node(_) => 1,
            Value::Edge(_) => 2,
            Value::List(_) => 3,
            Value::Path(_) => 4,
            Value::Str(_) => 5,
            Value::Bool(_) => 6,
            Value::Int(_) | Value::Float(_) => 7,
            Value::Temporal(_) => 8,
            Value::Point(_) => 8,
            Value::Null => 9,
        }
    }
    match rank(a).cmp(&rank(b)) {
        Equal => match (a, b) {
            (Value::Int(x), Value::Int(y)) => x.cmp(y),
            (Value::Int(x), Value::Float(y)) => cmp_num(*x as f64, *y),
            (Value::Float(x), Value::Int(y)) => cmp_num(*x, *y as f64),
            (Value::Float(x), Value::Float(y)) => cmp_num(*x, *y),
            (Value::Str(x), Value::Str(y)) => x.cmp(y),
            (Value::Bool(x), Value::Bool(y)) => x.cmp(y),
            (Value::List(x), Value::List(y)) => {
                for (xi, yi) in x.iter().zip(y.iter()) {
                    let o = cypher_cmp(xi, yi);
                    if o != Equal {
                        return o;
                    }
                }
                x.len().cmp(&y.len())
            }
            (Value::Temporal(x), Value::Temporal(y)) => x.cmp(y),
            (Value::Node(x), Value::Node(y)) => x.cmp(y),
            (Value::Edge(x), Value::Edge(y)) => x.cmp(y),
            (Value::Path(x), Value::Path(y)) => x.cmp(y),
            (Value::Map(x), Value::Map(y)) => {
                for ((ak, av), (bk, bv)) in x.iter().zip(y.iter()) {
                    let o = ak.cmp(bk).then_with(|| cypher_cmp(av, bv));
                    if o != Equal {
                        return o;
                    }
                }
                x.len().cmp(&y.len())
            }
            _ => Equal,
        },
        o => o,
    }
}

fn cmp_num(x: f64, y: f64) -> std::cmp::Ordering {
    use std::cmp::Ordering::*;
    match x.partial_cmp(&y) {
        Some(o) => o,
        None => match (x.is_nan(), y.is_nan()) {
            (true, true) => Equal,
            (true, false) => Greater,
            (false, true) => Less,
            _ => Equal,
        },
    }
}

/// Ordering comparison for `<`, `>`, `<=`, `>=` predicates.
/// Cross-type comparisons yield NULL (three-valued logic), per TCK.
fn ord3(a: &Value, b: &Value) -> Result<Option<std::cmp::Ordering>, EvalError> {
    use Value::*;
    use std::cmp::Ordering::*;
    if a.is_null() || b.is_null() {
        return Ok(None);
    }
    // numbers compare numerically across int/float
    if let (Some(x), Some(y)) = (as_f64(a), as_f64(b)) {
        return Ok(Some(cmp_num(x, y)));
    }
    let ord = match (a, b) {
        (Bool(x), Bool(y)) => x.cmp(y),
        (Str(x), Str(y)) => x.cmp(y),
        (List(x), List(y)) => {
            for (xi, yi) in x.iter().zip(y.iter()) {
                match ord3(xi, yi)? {
                    Some(Equal) => continue,
                    Some(o) => return Ok(Some(o)),
                    None => return Ok(None),
                }
            }
            return Ok(Some(x.len().cmp(&y.len())));
        }
        (Node(x), Node(y)) => x.cmp(y),
        (Edge(x), Edge(y)) => x.cmp(y),
        (Path(x), Path(y)) => x.cmp(y),
        (Temporal(x), Temporal(y)) if same_temporal_kind(x, y) => x.cmp(y),
        // different types: NULL, not an error (TCK Comparison2)
        _ => return Ok(None),
    };
    Ok(Some(ord))
}

/// Kleene AND/OR/XOR/NOT over Option<bool> (None = NULL).
fn same_temporal_kind(a: &gainsay_graph::Temporal, b: &gainsay_graph::Temporal) -> bool {
    use gainsay_graph::Temporal::*;
    matches!(
        (a, b),
        (Date { .. }, Date { .. })
            | (Time { .. }, Time { .. })
            | (LocalTime { .. }, LocalTime { .. })
            | (LocalDateTime { .. }, LocalDateTime { .. })
            | (DateTime { .. }, DateTime { .. })
            | (Duration { .. }, Duration { .. })
    )
}

fn kleene_and(a: Option<bool>, b: Option<bool>) -> Option<bool> {
    match (a, b) {
        (Some(false), _) | (_, Some(false)) => Some(false),
        (Some(true), Some(true)) => Some(true),
        _ => None,
    }
}
fn kleene_or(a: Option<bool>, b: Option<bool>) -> Option<bool> {
    match (a, b) {
        (Some(true), _) | (_, Some(true)) => Some(true),
        (Some(false), Some(false)) => Some(false),
        _ => None,
    }
}
fn kleene_xor(a: Option<bool>, b: Option<bool>) -> Option<bool> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x ^ y),
        (Some(false), None) | (None, Some(false)) => None,
        (Some(true), None) | (None, Some(true)) => None,
        (None, None) => None,
    }
}

fn bool3(v: &Value, what: &str) -> Result<Option<bool>, EvalError> {
    match v {
        Value::Bool(b) => Ok(Some(*b)),
        Value::Null => Ok(None),
        other => Err(EvalError::Type(format!(
            "{what} expects a boolean, got {}",
            type_name(other)
        ))),
    }
}

/// Aggregate function names (lowercase).
const AGGREGATES: &[&str] = &[
    "count",
    "sum",
    "avg",
    "min",
    "max",
    "collect",
    "percentilecont",
    "percentiledisc",
    "stdev",
    "stdevp",
];

/// Visit every expression inside a query's clauses (including FOREACH
/// bodies and UNION branches). Used for EXISTS subquery analysis.
pub(crate) fn for_each_query_expr<'a>(q: &'a gainsay_parse::Query, f: &mut impl FnMut(&'a Expr)) {
    for c in &q.clauses {
        for_each_clause_expr(c, f);
    }
    for u in &q.unions {
        for_each_query_expr(&u.query, f);
    }
}

pub(crate) fn for_each_clause_expr<'a>(c: &'a gainsay_parse::Clause, f: &mut impl FnMut(&'a Expr)) {
    use gainsay_parse::Clause;
    match c {
        Clause::Match(m) => {
            for p in &m.patterns {
                for part in &p.parts {
                    match part {
                        gainsay_parse::PatternPart::Node(n) => {
                            for (_, e) in &n.props {
                                f(e);
                            }
                        }
                        gainsay_parse::PatternPart::Rel(r) => {
                            for (_, e) in &r.props {
                                f(e);
                            }
                        }
                    }
                }
            }
            if let Some(w) = &m.where_ {
                f(w);
            }
        }
        Clause::With(p) | Clause::Return(p) => {
            for e in &p.items {
                f(e);
            }
            if let Some(w) = &p.where_ {
                f(w);
            }
            for o in &p.order_by {
                f(&o.expr);
            }
            if let Some(s) = &p.skip {
                f(s);
            }
            if let Some(l) = &p.limit {
                f(l);
            }
        }
        Clause::Unwind(u) => f(&u.expr),
        Clause::Create(c) => {
            for p in &c.patterns {
                for part in &p.parts {
                    match part {
                        gainsay_parse::PatternPart::Node(n) => {
                            for (_, e) in &n.props {
                                f(e);
                            }
                        }
                        gainsay_parse::PatternPart::Rel(r) => {
                            for (_, e) in &r.props {
                                f(e);
                            }
                        }
                    }
                }
            }
        }
        Clause::Merge(c) => {
            for p in &c.patterns {
                for part in &p.parts {
                    match part {
                        gainsay_parse::PatternPart::Node(n) => {
                            for (_, e) in &n.props {
                                f(e);
                            }
                        }
                        gainsay_parse::PatternPart::Rel(r) => {
                            for (_, e) in &r.props {
                                f(e);
                            }
                        }
                    }
                }
            }
        }
        Clause::Set(c) => {
            for i in &c.items {
                f(&i.target);
                f(&i.value);
            }
        }
        Clause::Delete(c) => {
            for e in &c.exprs {
                f(e);
            }
        }
        Clause::Remove(c) => {
            for e in &c.items {
                f(e);
            }
        }
        Clause::Foreach(fc) => {
            f(&fc.list);
            for ic in &fc.clauses {
                for_each_clause_expr(ic, f);
            }
        }
    }
}

/// Volatile functions whose results may differ per call - banned inside
/// aggregate arguments (TCK NonConstantExpression).
pub fn contains_volatile(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Call { name, args, .. } => {
            let l = name.to_ascii_lowercase();
            if matches!(l.as_str(), "rand" | "randomuuid" | "timestamp") {
                return true;
            }
            args.iter().any(contains_volatile)
        }
        ExprKind::List(xs) => xs.iter().any(contains_volatile),
        ExprKind::Map(entries) => entries.iter().any(|(_, v)| contains_volatile(v)),
        ExprKind::Prop { base, .. } => contains_volatile(base),
        ExprKind::Index { base, idx } => contains_volatile(base) || contains_volatile(idx),
        ExprKind::Slice { base, lower, upper } => {
            contains_volatile(base)
                || lower.as_deref().map(contains_volatile).unwrap_or(false)
                || upper.as_deref().map(contains_volatile).unwrap_or(false)
        }
        ExprKind::Unary { expr, .. } => contains_volatile(expr),
        ExprKind::Binary { left, right, .. } => contains_volatile(left) || contains_volatile(right),
        ExprKind::IsNull { expr, .. } => contains_volatile(expr),
        ExprKind::In { expr, list, .. } => contains_volatile(expr) || contains_volatile(list),
        ExprKind::StrPred { expr, pattern, .. } => {
            contains_volatile(expr) || contains_volatile(pattern)
        }
        ExprKind::LabelTest { expr, .. } => contains_volatile(expr),
        ExprKind::Case {
            operand,
            whens,
            else_,
        } => {
            operand.as_deref().map(contains_volatile).unwrap_or(false)
                || whens
                    .iter()
                    .any(|(w, t)| contains_volatile(w) || contains_volatile(t))
                || else_.as_deref().map(contains_volatile).unwrap_or(false)
        }
        ExprKind::ListComp {
            list, filter, body, ..
        } => {
            contains_volatile(list)
                || filter.as_deref().map(contains_volatile).unwrap_or(false)
                || body.as_deref().map(contains_volatile).unwrap_or(false)
        }
        ExprKind::PatternComp { pattern, body } => {
            let pat_has = pattern.parts.iter().any(|p| match p {
                gainsay_parse::PatternPart::Node(n) => {
                    n.props.iter().any(|(_, e)| contains_volatile(e))
                }
                gainsay_parse::PatternPart::Rel(r) => {
                    r.props.iter().any(|(_, e)| contains_volatile(e))
                }
            });
            pat_has || contains_volatile(body)
        }
        ExprKind::Quantifier { list, filter, .. } => {
            contains_volatile(list) || filter.as_deref().map(contains_volatile).unwrap_or(false)
        }
        ExprKind::PatternPred { pattern } => pattern.parts.iter().any(|p| match p {
            gainsay_parse::PatternPart::Node(n) => {
                n.props.iter().any(|(_, e)| contains_volatile(e))
            }
            gainsay_parse::PatternPart::Rel(r) => r.props.iter().any(|(_, e)| contains_volatile(e)),
        }),
        ExprKind::ExistsSub { query } => {
            let mut found = false;
            for_each_query_expr(query, &mut |e| found |= contains_volatile(e));
            found
        }
        _ => false,
    }
}

pub fn is_aggregate_name(name: &str) -> bool {
    AGGREGATES.contains(&name.to_ascii_lowercase().as_str())
}

/// Does this expression contain an aggregate call anywhere?
pub fn contains_aggregate(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Call { name, args, .. } => {
            is_aggregate_name(name) || args.iter().any(contains_aggregate)
        }
        ExprKind::List(xs) => xs.iter().any(contains_aggregate),
        ExprKind::Map(entries) => entries.iter().any(|(_, v)| contains_aggregate(v)),
        ExprKind::Prop { base, .. } => contains_aggregate(base),
        ExprKind::Index { base, idx } => contains_aggregate(base) || contains_aggregate(idx),
        ExprKind::Slice { base, lower, upper } => {
            contains_aggregate(base)
                || lower.as_deref().map(contains_aggregate).unwrap_or(false)
                || upper.as_deref().map(contains_aggregate).unwrap_or(false)
        }
        ExprKind::Unary { expr, .. } => contains_aggregate(expr),
        ExprKind::Binary { left, right, .. } => {
            contains_aggregate(left) || contains_aggregate(right)
        }
        ExprKind::IsNull { expr, .. } => contains_aggregate(expr),
        ExprKind::In { expr, list, .. } => contains_aggregate(expr) || contains_aggregate(list),
        ExprKind::StrPred { expr, pattern, .. } => {
            contains_aggregate(expr) || contains_aggregate(pattern)
        }
        ExprKind::LabelTest { expr, .. } => contains_aggregate(expr),
        ExprKind::Case {
            operand,
            whens,
            else_,
        } => {
            operand.as_deref().map(contains_aggregate).unwrap_or(false)
                || whens
                    .iter()
                    .any(|(w, t)| contains_aggregate(w) || contains_aggregate(t))
                || else_.as_deref().map(contains_aggregate).unwrap_or(false)
        }
        ExprKind::ListComp {
            list, filter, body, ..
        } => {
            contains_aggregate(list)
                || filter.as_deref().map(contains_aggregate).unwrap_or(false)
                || body.as_deref().map(contains_aggregate).unwrap_or(false)
        }
        ExprKind::PatternComp { pattern, body } => {
            let pat_has = pattern.parts.iter().any(|p| match p {
                gainsay_parse::PatternPart::Node(n) => {
                    n.props.iter().any(|(_, e)| contains_aggregate(e))
                }
                gainsay_parse::PatternPart::Rel(r) => {
                    r.props.iter().any(|(_, e)| contains_aggregate(e))
                }
            });
            pat_has || contains_aggregate(body)
        }
        ExprKind::Quantifier { list, filter, .. } => {
            contains_aggregate(list) || filter.as_deref().map(contains_aggregate).unwrap_or(false)
        }
        ExprKind::PatternPred { pattern } => pattern.parts.iter().any(|p| match p {
            gainsay_parse::PatternPart::Node(n) => {
                n.props.iter().any(|(_, e)| contains_aggregate(e))
            }
            gainsay_parse::PatternPart::Rel(r) => {
                r.props.iter().any(|(_, e)| contains_aggregate(e))
            }
        }),
        // Aggregates inside an EXISTS subquery are scoped to that subquery's
        // own projection - they do not make the outer expression an aggregate.
        ExprKind::ExistsSub { .. } => false,
        _ => false,
    }
}

/// Evaluate an expression. `group` is Some only inside grouped projections.
pub fn eval(
    e: &Expr,
    env: &Binding,
    group: Option<&GroupCtx<'_>>,
    ctx: &mut Ctx<'_>,
) -> Result<Value, EvalError> {
    ctx.tick()?;
    match &e.kind {
        ExprKind::Star => Err(EvalError::Other(
            "`*` projection must be expanded before evaluation".into(),
        )),
        ExprKind::Lit(v) => Ok(v.clone()),
        ExprKind::List(items) => {
            let mut out = Vec::with_capacity(items.len());
            for it in items {
                out.push(eval(it, env, group, ctx)?);
            }
            Ok(Value::List(out))
        }
        ExprKind::Map(entries) => {
            let mut map = std::collections::BTreeMap::new();
            for (k, v) in entries {
                map.insert(k.clone(), eval(v, env, group, ctx)?);
            }
            Ok(Value::Map(map))
        }
        ExprKind::Var(name) => env
            .get(name)
            .cloned()
            .ok_or_else(|| EvalError::UnboundVar(name.clone())),
        ExprKind::Param(name) => ctx
            .cfg
            .params
            .get(name)
            .cloned()
            .ok_or_else(|| EvalError::UnboundVar(format!("${name}"))),
        ExprKind::Prop { base, key } => {
            let b = eval(base, env, group, ctx)?;
            prop_access(&b, key, ctx.graph)
        }
        ExprKind::LabelTest { expr, labels } => {
            let v = eval(expr, env, group, ctx)?;
            label_test(&v, labels, ctx.graph)
        }
        ExprKind::Index { base, idx } => {
            let b = eval(base, env, group, ctx)?;
            let i = eval(idx, env, group, ctx)?;
            index_access(&b, &i, ctx.graph)
        }
        ExprKind::Slice { base, lower, upper } => {
            let b = eval(base, env, group, ctx)?;
            let lo = match lower {
                Some(e) => eval(e, env, group, ctx)?,
                None => Value::Null,
            };
            let hi = match upper {
                Some(e) => eval(e, env, group, ctx)?,
                None => Value::Null,
            };
            // an explicitly-null bound yields null; a missing bound is unbounded
            let explicit_null =
                (lower.is_some() && lo.is_null()) || (upper.is_some() && hi.is_null());
            if explicit_null {
                return Ok(Value::Null);
            }
            match b {
                Value::Null => Ok(Value::Null),
                Value::List(xs) => {
                    let n = xs.len() as i64;
                    let norm = |v: &Value| -> Result<i64, EvalError> {
                        match v {
                            Value::Null => Ok(0), // missing bound handled above
                            Value::Int(i) => {
                                let i = if *i < 0 { n + *i } else { *i };
                                Ok(i.clamp(0, n))
                            }
                            other => Err(EvalError::Type(format!(
                                "list slice bounds must be integers, got {}",
                                type_name(other)
                            ))),
                        }
                    };
                    let lo_i = if lower.is_some() { norm(&lo)? } else { 0 };
                    let hi_i = if upper.is_some() { norm(&hi)? } else { n };
                    if hi_i <= lo_i {
                        Ok(Value::List(Vec::new()))
                    } else {
                        Ok(Value::List(xs[lo_i as usize..hi_i as usize].to_vec()))
                    }
                }
                other => Err(EvalError::Type(format!(
                    "cannot slice {}",
                    type_name(&other)
                ))),
            }
        }
        ExprKind::Unary { op, expr } => {
            let v = eval(expr, env, group, ctx)?;
            unary(*op, &v)
        }
        ExprKind::Binary { op, left, right } => {
            // Kleene ops short-circuit on decided values but must still eval
            // both sides for error semantics parity; eval both.
            let l = eval(left, env, group, ctx)?;
            let r = eval(right, env, group, ctx)?;
            binary(*op, &l, &r)
        }
        ExprKind::IsNull { expr, negated } => {
            let v = eval(expr, env, group, ctx)?;
            let b = v.is_null() ^ negated;
            Ok(Value::Bool(b))
        }
        ExprKind::In {
            expr,
            list,
            negated,
        } => {
            let needle = eval(expr, env, group, ctx)?;
            let lv = eval(list, env, group, ctx)?;
            let items = match lv {
                Value::List(xs) => xs,
                Value::Null => return Ok(Value::Null),
                other => {
                    return Err(EvalError::Type(format!(
                        "IN expects a list on the right, got {}",
                        type_name(&other)
                    )));
                }
            };
            let mut saw_null = false;
            for item in &items {
                match eq3(&needle, item)? {
                    Some(true) => {
                        return Ok(Value::Bool(!negated));
                    }
                    Some(false) => {}
                    None => saw_null = true,
                }
            }
            if saw_null {
                Ok(Value::Null)
            } else {
                Ok(Value::Bool(*negated))
            }
        }
        ExprKind::StrPred {
            op,
            expr,
            pattern,
            negated,
        } => {
            let s = eval(expr, env, group, ctx)?;
            let p = eval(pattern, env, group, ctx)?;
            str_pred(*op, &s, &p, *negated)
        }
        ExprKind::Case {
            operand,
            whens,
            else_,
        } => eval_case(operand, whens, else_, env, group, ctx),
        ExprKind::Call {
            name,
            distinct,
            args,
            star,
        } => eval_call(name, *distinct, args, *star, env, group, ctx),
        ExprKind::ListComp {
            var,
            list,
            filter,
            body,
        } => {
            let lv = eval(list, env, group, ctx)?;
            let items = match lv {
                Value::List(xs) => xs,
                Value::Null => return Ok(Value::List(Vec::new())),
                other => {
                    return Err(EvalError::Type(format!(
                        "list comprehension expects a list, got {}",
                        type_name(&other)
                    )));
                }
            };
            let mut out = Vec::new();
            for item in items {
                ctx.tick()?;
                let mut b = env.clone();
                b.insert(var.clone(), item);
                if let Some(f) = filter {
                    // inner scope: no aggregation inside a comprehension
                    let v = eval(f, &b, None, ctx)?;
                    if !truthy(&v)? {
                        continue;
                    }
                }
                match body {
                    Some(be) => out.push(eval(be, &b, None, ctx)?),
                    None => out.push(b.get(var).cloned().unwrap_or(Value::Null)),
                }
            }
            Ok(Value::List(out))
        }
        ExprKind::PatternComp { pattern, body } => {
            let mut matches = Vec::new();
            crate::exec::match_pattern(pattern, env.clone(), BTreeSet::new(), ctx, &mut matches)
                .map_err(|e| match e {
                    crate::ExecError::Eval(ev) => ev,
                    other => EvalError::Other(other.to_string()),
                })?;
            let mut out = Vec::with_capacity(matches.len());
            for (b, _used) in matches {
                out.push(eval(body, &b, None, ctx)?);
            }
            Ok(Value::List(out))
        }
        ExprKind::ExistsSub { query } => {
            let hit = crate::exec::exists_subquery(query, env, ctx.graph, ctx.cfg).map_err(
                |e| match e {
                    crate::ExecError::Eval(ev) => ev,
                    other => EvalError::Other(other.to_string()),
                },
            )?;
            Ok(Value::Bool(hit))
        }
        ExprKind::Quantifier {
            op,
            var,
            list,
            filter,
        } => {
            let lv = eval(list, env, group, ctx)?;
            let items = match lv {
                Value::List(xs) => xs,
                Value::Null => return Ok(Value::Null),
                other => {
                    return Err(EvalError::Type(format!(
                        "quantifier expects a list, got {}",
                        type_name(&other)
                    )));
                }
            };
            // Kleene-style aggregation over per-element predicate results.
            let mut true_count = 0u64;
            let mut saw_false = false;
            let mut saw_null = false;
            for item in items {
                ctx.tick()?;
                let mut b = env.clone();
                b.insert(var.clone(), item);
                let v = match filter {
                    Some(f) => eval(f, &b, None, ctx)?,
                    // no WHERE: the element itself is the predicate
                    None => b.get(var).cloned().unwrap_or(Value::Null),
                };
                match v {
                    Value::Bool(true) => true_count += 1,
                    Value::Bool(false) => saw_false = true,
                    Value::Null => saw_null = true,
                    other => {
                        return Err(EvalError::Type(format!(
                            "quantifier predicate expects a boolean, got {}",
                            type_name(&other)
                        )));
                    }
                }
            }
            let res = match op {
                // ALL: false if any false; else null if any null; else true
                QuantOp::All => {
                    if saw_false {
                        Some(false)
                    } else if saw_null {
                        None
                    } else {
                        Some(true)
                    }
                }
                // ANY: true if any true; else null if any null; else false
                QuantOp::Any => {
                    if true_count > 0 {
                        Some(true)
                    } else if saw_null {
                        None
                    } else {
                        Some(false)
                    }
                }
                // NONE: true if all false; null if any null and none true
                QuantOp::None => {
                    if true_count > 0 {
                        Some(false)
                    } else if saw_null {
                        None
                    } else {
                        Some(true)
                    }
                }
                // SINGLE: exactly one true
                QuantOp::Single => {
                    if true_count > 1 {
                        Some(false)
                    } else if true_count == 1 {
                        if saw_null { None } else { Some(true) }
                    } else if saw_null {
                        None
                    } else {
                        Some(false)
                    }
                }
            };
            Ok(match res {
                Some(b) => Value::Bool(b),
                None => Value::Null,
            })
        }
        ExprKind::PatternPred { pattern } => {
            let mut matches = Vec::new();
            crate::exec::match_pattern(pattern, env.clone(), BTreeSet::new(), ctx, &mut matches)
                .map_err(|e| match e {
                    crate::ExecError::Eval(ev) => ev,
                    other => EvalError::Other(other.to_string()),
                })?;
            Ok(Value::Bool(!matches.is_empty()))
        }
    }
}

/// Accessing properties/labels of an entity deleted earlier in the same
/// query is a runtime error (TCK DeletedEntityAccess). `type()`/`id()` on
/// tombstones remain legal.
fn check_live(v: &Value, graph: &Graph) -> Result<(), EvalError> {
    let deleted = match v {
        Value::Node(id) => graph.is_node_deleted(*id),
        Value::Edge(id) => graph.is_edge_deleted(*id),
        _ => false,
    };
    if deleted {
        return Err(EvalError::Other(format!(
            "EntityNotFound: {} has been deleted",
            type_name(v)
        )));
    }
    Ok(())
}

fn prop_access(base: &Value, key: &str, graph: &Graph) -> Result<Value, EvalError> {
    match base {
        Value::Null => Ok(Value::Null),
        Value::Node(id) => {
            check_live(base, graph)?;
            Ok(graph
                .node(*id)
                .and_then(|n| n.props.get(key).cloned())
                .unwrap_or(Value::Null))
        }
        Value::Edge(id) => {
            check_live(base, graph)?;
            Ok(graph
                .edge(*id)
                .and_then(|e| e.props.get(key).cloned())
                .unwrap_or(Value::Null))
        }
        Value::Map(m) => Ok(m.get(key).cloned().unwrap_or(Value::Null)),
        other => Err(EvalError::Type(format!(
            "cannot access property `{key}` on {}",
            type_name(other)
        ))),
    }
}

/// `expr:Label` predicate. NULL -> NULL; node -> has ALL listed labels;
/// anything else is a type error.
fn label_test(v: &Value, labels: &[String], graph: &Graph) -> Result<Value, EvalError> {
    match v {
        Value::Null => Ok(Value::Null),
        Value::Node(id) => {
            check_live(v, graph)?;
            let node = graph.node(*id);
            let ok = node.is_some_and(|n| labels.iter().all(|l| n.labels.contains(l)));
            Ok(Value::Bool(ok))
        }
        // `:Label` on a relationship tests its type (TCK Graph5).
        Value::Edge(id) => {
            let ok = graph.edge(*id).is_some_and(|e| labels.contains(&e.ty));
            Ok(Value::Bool(ok))
        }
        other => Err(EvalError::Type(format!(
            "label predicate requires a node, got {}",
            type_name(other)
        ))),
    }
}

fn index_access(base: &Value, idx: &Value, graph: &Graph) -> Result<Value, EvalError> {
    match (base, idx) {
        (Value::Node(_), Value::Str(k))
        | (Value::Edge(_), Value::Str(k))
        | (Value::Map(_), Value::Str(k)) => prop_access(base, k, graph),
        (Value::Null, _) | (_, Value::Null) => Ok(Value::Null),
        (Value::List(xs), Value::Int(i)) => {
            if *i < 0 || *i as usize >= xs.len() {
                Ok(Value::Null) // out of bounds -> null (open question)
            } else {
                Ok(xs[*i as usize].clone())
            }
        }
        _ => Err(EvalError::Type(format!(
            "cannot index {} with {}",
            type_name(base),
            type_name(idx)
        ))),
    }
}

fn unary(op: UnOp, v: &Value) -> Result<Value, EvalError> {
    match op {
        UnOp::Not => match bool3(v, "NOT")? {
            Some(b) => Ok(Value::Bool(!b)),
            None => Ok(Value::Null),
        },
        UnOp::Neg => match v {
            Value::Null => Ok(Value::Null),
            Value::Int(i) => i.checked_neg().map(Value::Int).ok_or(EvalError::Overflow),
            Value::Float(f) => Ok(Value::Float(-f)),
            other => Err(EvalError::Type(format!(
                "cannot negate {}",
                type_name(other)
            ))),
        },
    }
}

fn binary(op: BinOp, l: &Value, r: &Value) -> Result<Value, EvalError> {
    use BinOp::*;
    match op {
        And | Or | Xor => {
            let a = bool3(l, "AND/OR/XOR")?;
            let b = bool3(r, "AND/OR/XOR")?;
            let v = match op {
                And => kleene_and(a, b),
                Or => kleene_or(a, b),
                _ => kleene_xor(a, b),
            };
            Ok(v.map(Value::Bool).unwrap_or(Value::Null))
        }
        Eq | Ne => {
            let eq = eq3(l, r)?;
            Ok(match (op, eq) {
                (Eq, Some(b)) => Value::Bool(b),
                (Ne, Some(b)) => Value::Bool(!b),
                _ => Value::Null,
            })
        }
        Lt | Le | Gt | Ge => {
            // IEEE: ordered comparisons against NaN are always false
            // (but cross-type still yields NULL via ord3 below).
            if let (Some(x), Some(y)) = (as_f64(l), as_f64(r))
                && (x.is_nan() || y.is_nan())
            {
                return Ok(Value::Bool(false));
            }
            let o = ord3(l, r)?;
            Ok(match (op, o) {
                (Lt, Some(c)) => Value::Bool(c == std::cmp::Ordering::Less),
                (Le, Some(c)) => Value::Bool(c != std::cmp::Ordering::Greater),
                (Gt, Some(c)) => Value::Bool(c == std::cmp::Ordering::Greater),
                (Ge, Some(c)) => Value::Bool(c != std::cmp::Ordering::Less),
                _ => Value::Null,
            })
        }
        Add | Sub | Mul | Div | Mod => arith(op, l, r),
        Pow => {
            if l.is_null() || r.is_null() {
                return Ok(Value::Null);
            }
            let a = as_f64(l)
                .ok_or_else(|| EvalError::Type(format!("cannot apply ^ to {}", type_name(l))))?;
            let b = as_f64(r)
                .ok_or_else(|| EvalError::Type(format!("cannot apply ^ to {}", type_name(r))))?;
            Ok(Value::Float(a.powf(b)))
        }
    }
}

fn arith(op: BinOp, l: &Value, r: &Value) -> Result<Value, EvalError> {
    use BinOp::*;
    use Value::*;
    if l.is_null() || r.is_null() {
        return Ok(Null);
    }
    // string concat and list concat via +
    if op == Add {
        match (l, r) {
            (Str(a), Str(b)) => return Ok(Str(format!("{a}{b}"))),
            (List(a), List(b)) => {
                let mut out = a.clone();
                out.extend(b.iter().cloned());
                return Ok(List(out));
            }
            (List(a), other) => {
                let mut out = a.clone();
                out.push(other.clone());
                return Ok(List(out));
            }
            (other, List(b)) => {
                let mut out = vec![other.clone()];
                out.extend(b.iter().cloned());
                return Ok(List(out));
            }
            _ => {}
        }
        // temporal +/- duration arithmetic (duration+duration handled below)
        if let (Temporal(t), Temporal(gainsay_graph::Temporal::Duration { .. })) = (l, r)
            && !matches!(t, gainsay_graph::Temporal::Duration { .. })
        {
            let Value::Temporal(dur) = r else {
                unreachable!()
            };
            return match op {
                Add => temporal_add(*t, dur),
                Sub => temporal_add(*t, &negate_duration(*dur)),
                _ => Err(EvalError::Type(format!(
                    "cannot apply {} to {} and {}",
                    op_name(op),
                    type_name(l),
                    type_name(r)
                ))),
            };
        }
        if op == Add
            && let (Temporal(gainsay_graph::Temporal::Duration { .. }), Temporal(t)) = (l, r)
            && !matches!(t, gainsay_graph::Temporal::Duration { .. })
        {
            let Value::Temporal(dur) = l else {
                unreachable!()
            };
            return temporal_add(*t, dur);
        }
        if let (
            Temporal(gainsay_graph::Temporal::Duration { .. }),
            Temporal(gainsay_graph::Temporal::Duration { .. }),
        ) = (l, r)
        {
            let Value::Temporal(a) = l else {
                unreachable!()
            };
            let Value::Temporal(b) = r else {
                unreachable!()
            };
            return duration_arith(op, *a, *b);
        }
    }
    let li = match l {
        Int(i) => Some(*i),
        _ => None,
    };
    let ri = match r {
        Int(i) => Some(*i),
        _ => None,
    };
    if let (Some(a), Some(b)) = (li, ri) {
        return int_arith(op, a, b);
    }
    let a = as_f64(l)
        .ok_or_else(|| EvalError::Type(format!("cannot apply arithmetic to {}", type_name(l))))?;
    let b = as_f64(r)
        .ok_or_else(|| EvalError::Type(format!("cannot apply arithmetic to {}", type_name(r))))?;
    let v = match op {
        Add => a + b,
        Sub => a - b,
        Mul => a * b,
        Div => a / b, // IEEE: x/0 -> inf, 0/0 -> NaN
        Mod => a % b,
        _ => unreachable!(),
    };
    Ok(Float(v))
}

fn int_arith(op: BinOp, a: i64, b: i64) -> Result<Value, EvalError> {
    use BinOp::*;
    let v = match op {
        Add => a.checked_add(b),
        Sub => a.checked_sub(b),
        Mul => a.checked_mul(b),
        Div => {
            if b == 0 {
                return Err(EvalError::DivByZero);
            }
            // i64::MIN / -1 overflows
            return a.checked_div(b).map(Value::Int).ok_or(EvalError::Overflow);
        }
        Mod => {
            if b == 0 {
                return Err(EvalError::DivByZero);
            }
            return a.checked_rem(b).map(Value::Int).ok_or(EvalError::Overflow);
        }
        _ => unreachable!(),
    };
    v.map(Value::Int).ok_or(EvalError::Overflow)
}

fn op_name(op: BinOp) -> &'static str {
    match op {
        BinOp::Add => "+",
        BinOp::Sub => "-",
        BinOp::Mul => "*",
        BinOp::Div => "/",
        BinOp::Mod => "%",
        BinOp::Pow => "^",
        _ => "operator",
    }
}

fn negate_duration(d: gainsay_graph::Temporal) -> gainsay_graph::Temporal {
    match d {
        gainsay_graph::Temporal::Duration {
            months,
            days,
            nanos,
        } => gainsay_graph::Temporal::Duration {
            months: -months,
            days: -days,
            nanos: -nanos,
        },
        other => other,
    }
}

fn temporal_add(
    t: gainsay_graph::Temporal,
    dur: &gainsay_graph::Temporal,
) -> Result<Value, EvalError> {
    t.add(dur).map(Value::Temporal).map_err(EvalError::Type)
}

fn duration_arith(
    op: BinOp,
    a: gainsay_graph::Temporal,
    b: gainsay_graph::Temporal,
) -> Result<Value, EvalError> {
    use gainsay_graph::Temporal::Duration;
    let (
        Duration {
            months: am,
            days: ad,
            nanos: an,
        },
        Duration {
            months: bm,
            days: bd,
            nanos: bn,
        },
    ) = (a, b)
    else {
        return Err(EvalError::Type("expected durations".into()));
    };
    let sign = if op == BinOp::Sub { -1 } else { 1 };
    let r = Duration {
        months: am + sign * bm,
        days: ad + sign * bd,
        nanos: an + sign * bn,
    };
    Ok(Value::Temporal(r))
}

fn str_pred(op: StrPredOp, s: &Value, p: &Value, negated: bool) -> Result<Value, EvalError> {
    use StrPredOp::*;
    if s.is_null() || p.is_null() {
        return Ok(Value::Null);
    }
    let (Value::Str(s), Value::Str(p)) = (s, p) else {
        // openCypher: non-string operands yield null, not a type error
        return Ok(Value::Null);
    };
    let hit = match op {
        StartsWith => s.starts_with(p.as_str()),
        EndsWith => s.ends_with(p.as_str()),
        Contains => s.contains(p.as_str()),
        Regex => {
            // Neo4j =~ is a full-string match (Java String.matches semantics)
            let anchored = format!("^(?:{})$", p);
            let re = regex::Regex::new(&anchored)
                .map_err(|e| EvalError::Type(format!("invalid regular expression: {e}")))?;
            re.is_match(s)
        }
    };
    Ok(Value::Bool(hit ^ negated))
}

#[allow(clippy::too_many_arguments)]
fn eval_case(
    operand: &Option<Box<Expr>>,
    whens: &[(Expr, Expr)],
    else_: &Option<Box<Expr>>,
    env: &Binding,
    group: Option<&GroupCtx<'_>>,
    ctx: &mut Ctx<'_>,
) -> Result<Value, EvalError> {
    let op_val = match operand {
        Some(o) => Some(eval(o, env, group, ctx)?),
        None => None,
    };
    for (w, t) in whens {
        let matched = match &op_val {
            Some(ov) => match eq3(ov, &eval(w, env, group, ctx)?)? {
                Some(true) => true,
                Some(false) => false,
                None => false, // null comparison -> when does not match
            },
            None => truthy(&eval(w, env, group, ctx)?)?,
        };
        if matched {
            return eval(t, env, group, ctx);
        }
    }
    match else_ {
        Some(el) => eval(el, env, group, ctx),
        None => Ok(Value::Null),
    }
}

/// Names that are scalar (non-aggregate) functions we implement.
fn call_scalar(
    name: &str,
    distinct: bool,
    args: &[Expr],
    star: bool,
    env: &Binding,
    group: Option<&GroupCtx<'_>>,
    ctx: &mut Ctx<'_>,
) -> Result<Value, EvalError> {
    let lname = name.to_ascii_lowercase();
    let _ = distinct; // DISTINCT only meaningful for aggregates
    let _ = star;
    // Neo4j rejects calls with the wrong number of arguments; silently
    // ignoring extras would produce wrong results. Unknown names fall
    // through to UnsupportedFunction below.
    let arity_ok = match lname.as_str() {
        "coalesce" => !args.is_empty(),
        "pi" | "e" | "rand" | "timestamp" | "randomuuid" => args.is_empty(),
        "atan2" | "split" | "left" | "right" | "distance" => args.len() == 2,
        "point" => args.len() == 1,
        "replace" => args.len() == 3,
        "range" | "substring" => (2..=3).contains(&args.len()),
        "size" | "tointeger" | "toint" | "tofloat" | "tostring" | "id" | "labels" | "type"
        | "length" | "nodes" | "relationships" | "abs" | "sqrt" | "ceil" | "floor" | "round"
        | "sign" | "exp" | "log" | "log10" | "sin" | "cos" | "tan" | "asin" | "acos" | "atan"
        | "degrees" | "radians" | "sinh" | "cosh" | "tanh" | "head" | "tail" | "last" | "keys"
        | "values" | "properties" | "reverse" | "tolower" | "toupper" | "trim" | "ltrim"
        | "rtrim" | "date" | "time" | "localtime" | "localdatetime" | "datetime" | "duration" => {
            args.len() == 1
        }
        _ => true,
    };
    if !arity_ok {
        return Err(EvalError::Type(format!(
            "{lname}() called with {} argument(s)",
            args.len()
        )));
    }
    match lname.as_str() {
        "count" | "sum" | "avg" | "min" | "max" | "collect" | "percentilecont"
        | "percentiledisc" | "stdev" | "stdevp" => {
            // aggregate outside projection context
            Err(EvalError::AggregateOutsideProjection(lname))
        }
        "size" => {
            let v = eval_arg(args, 0, env, group, ctx)?;
            match v {
                Value::Null => Ok(Value::Null),
                Value::List(xs) => Ok(Value::Int(xs.len() as i64)),
                Value::Str(s) => Ok(Value::Int(s.chars().count() as i64)),
                other => Err(EvalError::Type(format!(
                    "size() expects a list or string, got {}",
                    type_name(&other)
                ))),
            }
        }
        "coalesce" => {
            for a in args {
                let v = eval(a, env, group, ctx)?;
                if !v.is_null() {
                    return Ok(v);
                }
            }
            Ok(Value::Null)
        }
        "tointeger" | "toint" => {
            let v = eval_arg(args, 0, env, group, ctx)?;
            to_integer(&v)
        }
        "tofloat" => {
            let v = eval_arg(args, 0, env, group, ctx)?;
            to_float(&v)
        }
        "tostring" => {
            let v = eval_arg(args, 0, env, group, ctx)?;
            to_string_value(&v)
        }
        "id" => {
            let v = eval_arg(args, 0, env, group, ctx)?;
            match v {
                Value::Null => Ok(Value::Null),
                Value::Node(id) | Value::Edge(id) => Ok(Value::Int(id as i64)),
                other => Err(EvalError::Type(format!(
                    "id() expects a node or relationship, got {}",
                    type_name(&other)
                ))),
            }
        }
        "labels" => {
            let v = eval_arg(args, 0, env, group, ctx)?;
            match v {
                Value::Null => Ok(Value::Null),
                Value::Node(id) => {
                    check_live(&Value::Node(id), ctx.graph)?;
                    match ctx.graph.node(id) {
                        Some(n) => Ok(Value::List(
                            n.labels.iter().cloned().map(Value::Str).collect(),
                        )),
                        None => Err(EvalError::Other(format!("node {id} not found"))),
                    }
                }
                other => Err(EvalError::Type(format!(
                    "labels() expects a node, got {}",
                    type_name(&other)
                ))),
            }
        }
        "type" => {
            let v = eval_arg(args, 0, env, group, ctx)?;
            match v {
                Value::Null => Ok(Value::Null),
                Value::Edge(id) => match ctx.graph.edge(id) {
                    Some(e) => Ok(Value::Str(e.ty.clone())),
                    None => Err(EvalError::Other(format!("edge {id} not found"))),
                },
                other => Err(EvalError::Type(format!(
                    "type() expects a relationship, got {}",
                    type_name(&other)
                ))),
            }
        }
        "length" => {
            let v = eval_arg(args, 0, env, group, ctx)?;
            match v {
                Value::Null => Ok(Value::Null),
                Value::Path(steps) => Ok(Value::Int((steps.len().saturating_sub(1)) as i64)),
                other => Err(EvalError::Type(format!(
                    "length() expects a path, got {}",
                    type_name(&other)
                ))),
            }
        }
        "nodes" | "relationships" => {
            let v = eval_arg(args, 0, env, group, ctx)?;
            match v {
                Value::Null => Ok(Value::Null),
                Value::Path(steps) => {
                    if lname == "nodes" {
                        Ok(Value::List(
                            steps.iter().map(|s| Value::Node(s.node)).collect(),
                        ))
                    } else {
                        Ok(Value::List(
                            steps
                                .iter()
                                .filter_map(|s| s.edge.map(Value::Edge))
                                .collect(),
                        ))
                    }
                }
                other => Err(EvalError::Type(format!(
                    "{lname}() expects a path, got {}",
                    type_name(&other)
                ))),
            }
        }
        "abs" => {
            let v = eval_arg(args, 0, env, group, ctx)?;
            match v {
                Value::Null => Ok(Value::Null),
                Value::Int(i) => Ok(Value::Int(i.checked_abs().ok_or(EvalError::Overflow)?)),
                Value::Float(f) => Ok(Value::Float(f.abs())),
                other => Err(EvalError::Type(format!(
                    "abs() expects a number, got {}",
                    type_name(&other)
                ))),
            }
        }
        "sqrt" => {
            let v = eval_arg(args, 0, env, group, ctx)?;
            match v {
                Value::Null => Ok(Value::Null),
                Value::Int(i) => Ok(Value::Float((i as f64).sqrt())),
                Value::Float(f) => Ok(Value::Float(f.sqrt())),
                other => Err(EvalError::Type(format!(
                    "sqrt() expects a number, got {}",
                    type_name(&other)
                ))),
            }
        }
        "ceil" | "floor" => {
            let v = eval_arg(args, 0, env, group, ctx)?;
            match v {
                Value::Null => Ok(Value::Null),
                Value::Int(_) => Ok(v),
                Value::Float(f) => Ok(Value::Float(if lname == "ceil" {
                    f.ceil()
                } else {
                    f.floor()
                })),
                other => Err(EvalError::Type(format!(
                    "{lname}() expects a number, got {}",
                    type_name(&other)
                ))),
            }
        }
        "round" => {
            let v = eval_arg(args, 0, env, group, ctx)?;
            match v {
                Value::Null => Ok(Value::Null),
                Value::Int(_) => Ok(v),
                Value::Float(f) => Ok(Value::Float(f.round())),
                other => Err(EvalError::Type(format!(
                    "round() expects a number, got {}",
                    type_name(&other)
                ))),
            }
        }
        "sign" => {
            let v = eval_arg(args, 0, env, group, ctx)?;
            match v {
                Value::Null => Ok(Value::Null),
                Value::Int(i) => Ok(Value::Int(i.signum())),
                Value::Float(f) => Ok(Value::Int(if f.is_nan() { 0 } else { f.signum() as i64 })),
                other => Err(EvalError::Type(format!(
                    "sign() expects a number, got {}",
                    type_name(&other)
                ))),
            }
        }
        "exp" | "log" | "log10" | "sin" | "cos" | "tan" | "asin" | "acos" | "atan" | "degrees"
        | "radians" | "sinh" | "cosh" | "tanh" => {
            let v = eval_arg(args, 0, env, group, ctx)?;
            match v {
                Value::Null => Ok(Value::Null),
                Value::Int(_) | Value::Float(_) => {
                    let f = as_f64(&v).unwrap();
                    let r = match lname.as_str() {
                        "exp" => f.exp(),
                        "log" => f.ln(),
                        "log10" => f.log10(),
                        "sin" => f.sin(),
                        "cos" => f.cos(),
                        "tan" => f.tan(),
                        "asin" => f.asin(),
                        "acos" => f.acos(),
                        "atan" => f.atan(),
                        "degrees" => f.to_degrees(),
                        "radians" => f.to_radians(),
                        "sinh" => f.sinh(),
                        "cosh" => f.cosh(),
                        _ => f.tanh(),
                    };
                    Ok(Value::Float(r))
                }
                other => Err(EvalError::Type(format!(
                    "{lname}() expects a number, got {}",
                    type_name(&other)
                ))),
            }
        }
        "atan2" => {
            let a = eval_arg(args, 0, env, group, ctx)?;
            let b = eval_arg(args, 1, env, group, ctx)?;
            match (&a, &b) {
                (Value::Null, _) | (_, Value::Null) => Ok(Value::Null),
                (Value::Int(_) | Value::Float(_), Value::Int(_) | Value::Float(_)) => {
                    Ok(Value::Float(as_f64(&a).unwrap().atan2(as_f64(&b).unwrap())))
                }
                (x, y) => Err(EvalError::Type(format!(
                    "atan2() expects numbers, got {} and {}",
                    type_name(x),
                    type_name(y)
                ))),
            }
        }
        "pi" | "e" => Ok(Value::Float(if lname == "pi" {
            std::f64::consts::PI
        } else {
            std::f64::consts::E
        })),
        "rand" => {
            if !args.is_empty() {
                // rand(seed) unsupported variant; still consume arg check
                let _ = eval_arg(args, 0, env, group, ctx)?;
            }
            Ok(Value::Float(ctx.rand_f64()))
        }
        "timestamp" => {
            let ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            Ok(Value::Int(ms))
        }
        "randomuuid" => {
            // UUIDv4 built from the seeded rng so runs stay reproducible
            let mut b = [0u8; 16];
            for chunk in b.chunks_mut(8) {
                chunk.copy_from_slice(&ctx.next_rand().to_le_bytes()[..chunk.len().min(8)]);
            }
            b[6] = (b[6] & 0x0f) | 0x40;
            b[8] = (b[8] & 0x3f) | 0x80;
            Ok(Value::Str(format!(
                "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
                b[0],
                b[1],
                b[2],
                b[3],
                b[4],
                b[5],
                b[6],
                b[7],
                b[8],
                b[9],
                b[10],
                b[11],
                b[12],
                b[13],
                b[14],
                b[15]
            )))
        }
        "point" => {
            let v = eval_arg(args, 0, env, group, ctx)?;
            let Value::Map(m) = v else {
                return Err(EvalError::Type(format!(
                    "point() expects a map, got {}",
                    type_name(&v)
                )));
            };
            let num = |k: &str| -> Result<f64, EvalError> {
                match m.get(k) {
                    Some(Value::Int(i)) => Ok(*i as f64),
                    Some(Value::Float(f)) => Ok(*f),
                    _ => Err(EvalError::Type(format!(
                        "point() map entry '{k}' must be a number"
                    ))),
                }
            };
            if m.contains_key("latitude") || m.contains_key("longitude") {
                let lat = num("latitude")?;
                let lon = num("longitude")?;
                if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) {
                    return Err(EvalError::Type(
                        "WGS84 point out of range (lat +/-90, lon +/-180)".into(),
                    ));
                }
                Ok(Value::Point(gainsay_graph::Point {
                    x: lon,
                    y: lat,
                    wgs84: true,
                }))
            } else {
                Ok(Value::Point(gainsay_graph::Point {
                    x: num("x")?,
                    y: num("y")?,
                    wgs84: false,
                }))
            }
        }
        "distance" => {
            let a = eval_arg(args, 0, env, group, ctx)?;
            let b = eval_arg(args, 1, env, group, ctx)?;
            let (Value::Point(p), Value::Point(q)) = (&a, &b) else {
                return Err(EvalError::Type(format!(
                    "distance() expects two points, got {} and {}",
                    type_name(&a),
                    type_name(&b)
                )));
            };
            if p.wgs84 != q.wgs84 {
                return Err(EvalError::Type(
                    "distance() requires both points to use the same CRS".into(),
                ));
            }
            let d = if p.wgs84 {
                // haversine on the sphere (mean earth radius, metres)
                let r = 6_371_008.8_f64;
                let to_rad = std::f64::consts::PI / 180.0;
                let dlat = (q.y - p.y) * to_rad;
                let dlon = (q.x - p.x) * to_rad;
                let h = (dlat / 2.0).sin().powi(2)
                    + (p.y.to_radians()).cos()
                        * (q.y.to_radians()).cos()
                        * (dlon / 2.0).sin().powi(2);
                2.0 * r * h.sqrt().asin()
            } else {
                ((q.x - p.x).powi(2) + (q.y - p.y).powi(2)).sqrt()
            };
            Ok(Value::Float(d))
        }
        "range" => {
            // integers only; 2-arg defaults step 1, 3-arg explicit
            let mut vals = Vec::new();
            for a in args.iter().take(3) {
                match eval(a, env, group, ctx)? {
                    Value::Int(i) => vals.push(i),
                    Value::Null => return Ok(Value::Null),
                    other => {
                        return Err(EvalError::Type(format!(
                            "range() expects integer arguments, got {}",
                            type_name(&other)
                        )));
                    }
                }
            }
            if vals.len() < 2 || vals.len() > 3 {
                return Err(EvalError::Type("range() expects 2 or 3 arguments".into()));
            }
            let (start, stop) = (vals[0], vals[1]);
            let step = if vals.len() == 3 { vals[2] } else { 1 };
            if step == 0 {
                return Err(EvalError::Other("range() step must not be 0".into()));
            }
            let mut out = Vec::new();
            let mut cur = start;
            if step > 0 {
                while cur <= stop {
                    out.push(Value::Int(cur));
                    match cur.checked_add(step) {
                        Some(n) => cur = n,
                        None => break,
                    }
                }
            } else {
                while cur >= stop {
                    out.push(Value::Int(cur));
                    match cur.checked_add(step) {
                        Some(n) => cur = n,
                        None => break,
                    }
                }
            }
            Ok(Value::List(out))
        }
        "head" | "tail" | "last" => {
            let v = eval_arg(args, 0, env, group, ctx)?;
            match v {
                Value::Null => Ok(Value::Null),
                Value::List(xs) => {
                    let n = xs.len();
                    let pick = match lname.as_str() {
                        "head" => xs.first(),
                        "last" => xs.last(),
                        _ => None,
                    };
                    if lname == "tail" {
                        Ok(Value::List(if n <= 1 {
                            Vec::new()
                        } else {
                            xs[1..].to_vec()
                        }))
                    } else {
                        Ok(pick.cloned().unwrap_or(Value::Null))
                    }
                }
                other => Err(EvalError::Type(format!(
                    "{lname}() expects a list, got {}",
                    type_name(&other)
                ))),
            }
        }
        "keys" => {
            let v = eval_arg(args, 0, env, group, ctx)?;
            match v {
                Value::Null => Ok(Value::Null),
                Value::Node(id) => {
                    check_live(&Value::Node(id), ctx.graph)?;
                    match ctx.graph.node(id) {
                        Some(n) => Ok(Value::List(
                            n.props.keys().cloned().map(Value::Str).collect(),
                        )),
                        None => Err(EvalError::Other(format!("node {id} not found"))),
                    }
                }
                Value::Edge(id) => {
                    check_live(&Value::Edge(id), ctx.graph)?;
                    match ctx.graph.edge(id) {
                        Some(e) => Ok(Value::List(
                            e.props.keys().cloned().map(Value::Str).collect(),
                        )),
                        None => Err(EvalError::Other(format!("edge {id} not found"))),
                    }
                }
                Value::Map(m) => Ok(Value::List(m.keys().cloned().map(Value::Str).collect())),
                other => Err(EvalError::Type(format!(
                    "keys() expects a node, relationship or map, got {}",
                    type_name(&other)
                ))),
            }
        }
        "values" => {
            let v = eval_arg(args, 0, env, group, ctx)?;
            match v {
                Value::Null => Ok(Value::Null),
                Value::Map(m) => Ok(Value::List(m.values().cloned().collect())),
                other => Err(EvalError::Type(format!(
                    "values() expects a map, got {}",
                    type_name(&other)
                ))),
            }
        }
        "properties" => {
            let v = eval_arg(args, 0, env, group, ctx)?;
            match v {
                Value::Null => Ok(Value::Null),
                Value::Node(id) => {
                    check_live(&Value::Node(id), ctx.graph)?;
                    match ctx.graph.node(id) {
                        Some(n) => Ok(Value::Map(n.props.clone())),
                        None => Err(EvalError::Other(format!("node {id} not found"))),
                    }
                }
                Value::Edge(id) => {
                    check_live(&Value::Edge(id), ctx.graph)?;
                    match ctx.graph.edge(id) {
                        Some(e) => Ok(Value::Map(e.props.clone())),
                        None => Err(EvalError::Other(format!("edge {id} not found"))),
                    }
                }
                // properties() on a map returns the map itself (Graph9 [4])
                Value::Map(m) => Ok(Value::Map(m.clone())),
                other => Err(EvalError::Type(format!(
                    "properties() expects a node or relationship, got {}",
                    type_name(&other)
                ))),
            }
        }
        "reverse" => {
            let v = eval_arg(args, 0, env, group, ctx)?;
            match v {
                Value::Null => Ok(Value::Null),
                Value::List(xs) => {
                    let mut xs = xs;
                    xs.reverse();
                    Ok(Value::List(xs))
                }
                Value::Str(s) => Ok(Value::Str(s.chars().rev().collect())),
                other => Err(EvalError::Type(format!(
                    "reverse() expects a list or string, got {}",
                    type_name(&other)
                ))),
            }
        }
        "tolower" | "toupper" => {
            let v = eval_arg(args, 0, env, group, ctx)?;
            match v {
                Value::Null => Ok(Value::Null),
                Value::Str(s) => Ok(Value::Str(if lname == "tolower" {
                    s.to_lowercase()
                } else {
                    s.to_uppercase()
                })),
                other => Err(EvalError::Type(format!(
                    "{lname}() expects a string, got {}",
                    type_name(&other)
                ))),
            }
        }
        "substring" => {
            let s = eval_arg(args, 0, env, group, ctx)?;
            let start = eval_arg(args, 1, env, group, ctx)?;
            let len_arg = if args.len() > 2 {
                Some(eval_arg(args, 2, env, group, ctx)?)
            } else {
                None
            };
            match (s, start, len_arg) {
                (Value::Null, _, _) | (_, Value::Null, _) | (_, _, Some(Value::Null)) => {
                    Ok(Value::Null)
                }
                (Value::Str(s), Value::Int(st), la) => {
                    let chars: Vec<char> = s.chars().collect();
                    let n = chars.len() as i64;
                    // negative indexes count from end; clamp to [0, n]
                    let norm = |i: i64| -> i64 {
                        let i = if i < 0 { n + i } else { i };
                        i.clamp(0, n)
                    };
                    let lo = norm(st);
                    let hi = match la {
                        Some(Value::Int(l)) => (lo + l.max(0)).min(n),
                        Some(other) => {
                            return Err(EvalError::Type(format!(
                                "substring() length must be an integer, got {}",
                                type_name(&other)
                            )));
                        }
                        None => n,
                    };
                    if hi <= lo {
                        Ok(Value::Str(String::new()))
                    } else {
                        Ok(Value::Str(chars[lo as usize..hi as usize].iter().collect()))
                    }
                }
                (x, y, z) => Err(EvalError::Type(format!(
                    "substring() expects (string, integer[, integer]), got {}, {}, {}",
                    type_name(&x),
                    type_name(&y),
                    z.as_ref().map(type_name).unwrap_or("absent")
                ))),
            }
        }
        "split" => {
            let s = eval_arg(args, 0, env, group, ctx)?;
            let sep = eval_arg(args, 1, env, group, ctx)?;
            match (s, sep) {
                (Value::Null, _) | (_, Value::Null) => Ok(Value::Null),
                (Value::Str(s), Value::Str(sep)) => {
                    if sep.is_empty() {
                        return Ok(Value::List(
                            s.chars().map(|c| Value::Str(c.to_string())).collect(),
                        ));
                    }
                    Ok(Value::List(
                        s.split(&sep as &str)
                            .map(|p| Value::Str(p.to_string()))
                            .collect(),
                    ))
                }
                (x, y) => Err(EvalError::Type(format!(
                    "split() expects strings, got {} and {}",
                    type_name(&x),
                    type_name(&y)
                ))),
            }
        }
        "replace" => {
            let s = eval_arg(args, 0, env, group, ctx)?;
            let find = eval_arg(args, 1, env, group, ctx)?;
            let rep = eval_arg(args, 2, env, group, ctx)?;
            match (s, find, rep) {
                (Value::Null, _, _) | (_, Value::Null, _) | (_, _, Value::Null) => Ok(Value::Null),
                (Value::Str(s), Value::Str(f), Value::Str(r)) => {
                    Ok(Value::Str(s.replace(&f as &str, &r as &str)))
                }
                (x, y, z) => Err(EvalError::Type(format!(
                    "replace() expects strings, got {}, {}, {}",
                    type_name(&x),
                    type_name(&y),
                    type_name(&z)
                ))),
            }
        }
        "trim" | "ltrim" | "rtrim" => {
            let v = eval_arg(args, 0, env, group, ctx)?;
            match v {
                Value::Null => Ok(Value::Null),
                Value::Str(s) => {
                    let out = match lname.as_str() {
                        "trim" => s.trim(),
                        "ltrim" => s.trim_start(),
                        _ => s.trim_end(),
                    };
                    Ok(Value::Str(out.to_string()))
                }
                other => Err(EvalError::Type(format!(
                    "{lname}() expects a string, got {}",
                    type_name(&other)
                ))),
            }
        }
        "left" | "right" => {
            let s = eval_arg(args, 0, env, group, ctx)?;
            let n = eval_arg(args, 1, env, group, ctx)?;
            match (s, n) {
                (Value::Null, _) | (_, Value::Null) => Ok(Value::Null),
                (Value::Str(s), Value::Int(n)) => {
                    let chars: Vec<char> = s.chars().collect();
                    let k = (n.max(0) as usize).min(chars.len());
                    let out: String = if lname == "left" {
                        chars[..k].iter().collect()
                    } else {
                        chars[chars.len() - k..].iter().collect()
                    };
                    Ok(Value::Str(out))
                }
                (x, y) => Err(EvalError::Type(format!(
                    "{lname}() expects (string, integer), got {} and {}",
                    type_name(&x),
                    type_name(&y)
                ))),
            }
        }
        "date" | "time" | "localtime" | "localdatetime" | "datetime" | "duration" => {
            let v = eval_arg(args, 0, env, group, ctx)?;
            temporal_fn(&lname, &v)
        }
        _ => Err(EvalError::UnsupportedFunction(name.to_string())),
    }
}

/// `date({year:..., month:..., ...})` and friends. Missing fields default:
/// month/day = 1, time fields = 0. `timezone` accepts 'Z', '+HH:MM', '-HH:MM'.
fn temporal_fn(name: &str, v: &Value) -> Result<Value, EvalError> {
    use gainsay_graph::Temporal;
    let Value::Map(m) = v else {
        return Err(EvalError::Type(format!(
            "{name}() expects a map argument, got {}",
            type_name(v)
        )));
    };
    let num = |k: &str, default: i64| -> Result<i64, EvalError> {
        match m.get(k) {
            None | Some(Value::Null) => Ok(default),
            Some(Value::Int(i)) => Ok(*i),
            Some(Value::Float(f)) if f.fract() == 0.0 => Ok(*f as i64),
            Some(other) => Err(EvalError::Type(format!(
                "{name}() field '{k}' must be a number, got {}",
                type_name(other)
            ))),
        }
    };
    let field_err = |msg: &str| EvalError::Type(format!("{name}(): {msg}"));

    if name == "duration" {
        // Neo4j duration() fields: years, months, weeks, days, hours,
        // minutes, seconds, milliseconds, microseconds, nanoseconds.
        let years = num("years", 0)?;
        let months = num("months", 0)? + years * 12;
        let weeks = num("weeks", 0)?;
        let days = num("days", 0)? + weeks * 7;
        let mut nanos: i128 = 0;
        for (k, mult) in [
            ("hours", 3_600_000_000_000i128),
            ("minutes", 60_000_000_000),
            ("seconds", 1_000_000_000),
            ("milliseconds", 1_000_000),
            ("microseconds", 1_000),
            ("nanoseconds", 1),
        ] {
            nanos += num(k, 0)? as i128 * mult;
        }
        if nanos > i64::MAX as i128 || nanos < i64::MIN as i128 {
            return Err(field_err("duration too large"));
        }
        return Ok(Value::Temporal(Temporal::Duration {
            months,
            days,
            nanos: nanos as i64,
        }));
    }

    let tz = match m.get("timezone") {
        None | Some(Value::Null) => 0i32,
        Some(Value::Str(s)) => {
            parse_timezone(s).ok_or_else(|| field_err(&format!("invalid timezone '{s}'")))?
        }
        Some(other) => {
            return Err(field_err(&format!(
                "timezone must be a string, got {}",
                type_name(other)
            )));
        }
    };

    let has_date = matches!(name, "date" | "localdatetime" | "datetime");
    let (year, month, day) = if has_date {
        let y = num("year", 0)?;
        let mo = num("month", 1)?;
        let d = num("day", 1)?;
        if !(1..=12).contains(&mo) {
            return Err(field_err("month out of range"));
        }
        if !(1..=31).contains(&d) {
            return Err(field_err("day out of range"));
        }
        (y, mo as u32, d as u32)
    } else {
        (0, 1, 1)
    };
    let _ = has_date;
    let hour = num("hour", 0)?;
    let minute = num("minute", 0)?;
    let second = num("second", 0)?;
    let nano = num("nanosecond", 0)?;
    if !(0..24).contains(&hour)
        || !(0..60).contains(&minute)
        || !(0..=60).contains(&second)
        || !(0..1_000_000_000).contains(&nano)
    {
        return Err(field_err("time field out of range"));
    }
    let (h, mi, s, ns) = (hour as u32, minute as u32, second as u32, nano as u32);

    Ok(Value::Temporal(match name {
        "date" => Temporal::Date { year, month, day },
        "localtime" => Temporal::LocalTime {
            hour: h,
            minute: mi,
            second: s,
            nano: ns,
        },
        "time" => Temporal::Time {
            hour: h,
            minute: mi,
            second: s,
            nano: ns,
            offset_secs: tz,
        },
        "localdatetime" => Temporal::LocalDateTime {
            year,
            month,
            day,
            hour: h,
            minute: mi,
            second: s,
            nano: ns,
        },
        "datetime" => Temporal::DateTime {
            year,
            month,
            day,
            hour: h,
            minute: mi,
            second: s,
            nano: ns,
            offset_secs: tz,
        },
        _ => unreachable!(),
    }))
}

/// Parse 'Z', '+HH:MM', '-HH:MM', '+HHMM', '+HH' into offset seconds.
fn parse_timezone(s: &str) -> Option<i32> {
    let s = s.trim();
    if s.eq_ignore_ascii_case("z") {
        return Some(0);
    }
    let (sign, rest) = match s.as_bytes().first()? {
        b'+' => (1i32, &s[1..]),
        b'-' => (-1i32, &s[1..]),
        _ => return None,
    };
    let (hh, mm) = if let Some((h, m)) = rest.split_once(':') {
        (h.parse::<i32>().ok()?, m.parse::<i32>().ok()?)
    } else if rest.len() == 4 {
        (
            rest[..2].parse::<i32>().ok()?,
            rest[2..].parse::<i32>().ok()?,
        )
    } else {
        (rest.parse::<i32>().ok()?, 0)
    };
    if !(0..24).contains(&hh) || !(0..60).contains(&mm) {
        return None;
    }
    Some(sign * (hh * 3600 + mm * 60))
}

fn eval_arg(
    args: &[Expr],
    i: usize,
    env: &Binding,
    group: Option<&GroupCtx<'_>>,
    ctx: &mut Ctx<'_>,
) -> Result<Value, EvalError> {
    args.get(i)
        .ok_or_else(|| EvalError::Type("missing function argument".into()))
        .and_then(|a| eval(a, env, group, ctx))
}

fn to_integer(v: &Value) -> Result<Value, EvalError> {
    match v {
        Value::Null => Ok(Value::Null),
        Value::Int(i) => Ok(Value::Int(*i)),
        Value::Float(f) => {
            if f.is_nan() || f.is_infinite() || *f > i64::MAX as f64 || *f < i64::MIN as f64 {
                return Err(EvalError::Type("toInteger out of range".into()));
            }
            Ok(Value::Int(f.trunc() as i64))
        }
        Value::Str(s) => s
            .trim()
            .parse::<i64>()
            .map(Value::Int)
            .map_err(|_| EvalError::Type(format!("toInteger cannot parse '{s}'"))),
        other => Err(EvalError::Type(format!(
            "toInteger expects a number or string, got {}",
            type_name(other)
        ))),
    }
}

fn to_float(v: &Value) -> Result<Value, EvalError> {
    match v {
        Value::Null => Ok(Value::Null),
        Value::Int(i) => Ok(Value::Float(*i as f64)),
        Value::Float(f) => Ok(Value::Float(*f)),
        Value::Str(s) => s
            .trim()
            .parse::<f64>()
            .map(Value::Float)
            .map_err(|_| EvalError::Type(format!("toFloat cannot parse '{s}'"))),
        other => Err(EvalError::Type(format!(
            "toFloat expects a number or string, got {}",
            type_name(other)
        ))),
    }
}

fn to_string_value(v: &Value) -> Result<Value, EvalError> {
    match v {
        Value::Null => Ok(Value::Null),
        Value::Bool(b) => Ok(Value::Str(b.to_string())),
        Value::Int(i) => Ok(Value::Str(i.to_string())),
        Value::Float(f) => {
            if f.is_nan() || f.is_infinite() {
                return Err(EvalError::Type("cannot stringify NaN/inf".into()));
            }
            Ok(Value::Str(format!("{f}")))
        }
        Value::Str(s) => Ok(Value::Str(s.clone())),
        Value::List(xs) => {
            let mut parts = Vec::with_capacity(xs.len());
            for x in xs {
                match to_string_value(x)? {
                    Value::Str(s) => parts.push(s),
                    Value::Null => parts.push("null".into()),
                    other => {
                        return Err(EvalError::Type(format!(
                            "toString cannot stringify {}",
                            type_name(&other)
                        )));
                    }
                }
            }
            Ok(Value::Str(format!("[{}]", parts.join(", "))))
        }
        Value::Temporal(t) => Ok(Value::Str(t.display())),
        other => Err(EvalError::Type(format!(
            "toString cannot stringify {}",
            type_name(other)
        ))),
    }
}

/// Evaluate a desugared map projection `base { ... }`.
/// args[0] is the base expr; each later arg is a `{k, e}` item map where
/// `k` is Null for `.*` (merge all source props) or the output key string.
fn eval_map_projection(
    args: &[Expr],
    env: &Binding,
    group: Option<&GroupCtx<'_>>,
    ctx: &mut Ctx<'_>,
) -> Result<Value, EvalError> {
    let base = eval(&args[0], env, group, ctx)?;
    // source properties for `.*` expansion
    let src_props: Option<BTreeMap<String, Value>> = match &base {
        Value::Null => return Ok(Value::Null),
        Value::Node(id) => {
            check_live(&base, ctx.graph)?;
            match ctx.graph.node(*id) {
                Some(n) => Some(n.props.clone()),
                None => return Err(EvalError::Other(format!("node {id} not found"))),
            }
        }
        Value::Edge(id) => {
            check_live(&base, ctx.graph)?;
            match ctx.graph.edge(*id) {
                Some(e) => Some(e.props.clone()),
                None => return Err(EvalError::Other(format!("edge {id} not found"))),
            }
        }
        Value::Map(m) => Some(m.clone()),
        other => {
            return Err(EvalError::Type(format!(
                "map projection requires a node, relationship or map, got {}",
                type_name(other)
            )));
        }
    };
    let mut out = BTreeMap::new();
    for item in &args[1..] {
        // item is an unevaluated `{k: lit, e: expr}` map literal
        let ExprKind::Map(entries) = &item.kind else {
            return Err(EvalError::Other("bad map projection item".into()));
        };
        let mut kv = None;
        let mut ev = None;
        for (k, e) in entries {
            match k.as_str() {
                "k" => kv = Some(eval(e, env, group, ctx)?),
                "e" => ev = Some(e),
                _ => {}
            }
        }
        match kv {
            None | Some(Value::Null) => {
                // `.*`: merge all source properties
                if let Some(p) = &src_props {
                    for (k, val) in p {
                        out.insert(k.clone(), val.clone());
                    }
                }
            }
            Some(Value::Str(key)) => {
                let e = ev.ok_or_else(|| EvalError::Other("bad map projection item".into()))?;
                let val = eval(e, env, group, ctx)?;
                if !val.is_null() {
                    out.insert(key.clone(), val);
                }
            }
            _ => return Err(EvalError::Other("bad map projection item".into())),
        }
    }
    Ok(Value::Map(out))
}

fn eval_call(
    name: &str,
    distinct: bool,
    args: &[Expr],
    star: bool,
    env: &Binding,
    group: Option<&GroupCtx<'_>>,
    ctx: &mut Ctx<'_>,
) -> Result<Value, EvalError> {
    let lname = name.to_ascii_lowercase();
    if name == MAP_PROJ_FN {
        return eval_map_projection(args, env, group, ctx);
    }
    if is_aggregate_name(&lname) {
        // percentiles take (value, p); all other aggregates take one arg.
        // count(*) carries no value argument (star flag instead).
        let want = if lname.starts_with("percentile") {
            2
        } else {
            1
        };
        if !star && args.len() != want {
            return Err(EvalError::Type(format!(
                "{lname}() called with {} argument(s)",
                args.len()
            )));
        }
        match group {
            Some(g) => eval_aggregate(&lname, distinct, args, star, env, g, ctx),
            None => Err(EvalError::AggregateOutsideProjection(lname)),
        }
    } else {
        call_scalar(name, distinct, args, star, env, group, ctx)
    }
}

/// Evaluate an aggregate over the group's rows. `env` is the representative
/// binding (unused for arg eval, which runs per row).
#[allow(clippy::too_many_arguments)]
fn eval_aggregate(
    name: &str,
    distinct: bool,
    args: &[Expr],
    star: bool,
    _env: &Binding,
    group: &GroupCtx<'_>,
    ctx: &mut Ctx<'_>,
) -> Result<Value, EvalError> {
    // Collect per-row argument values (skip nulls per aggregate rules).
    let mut vals: Vec<Value> = Vec::new();
    let mut count_star_rows = 0u64;
    for row in group.rows {
        ctx.tick()?;
        if star {
            count_star_rows += 1;
            continue;
        }
        let arg = args
            .first()
            .ok_or_else(|| EvalError::Type(format!("{name}() requires an argument")))?;
        if contains_aggregate(arg) {
            return Err(EvalError::Type(
                "nested aggregates are not supported".into(),
            ));
        }
        let v = eval(arg, row, None, ctx)?;
        if !v.is_null() {
            vals.push(v);
        }
    }
    if distinct && !star {
        let mut seen = BTreeSet::new();
        vals.retain(|v| seen.insert(v.clone()));
    }
    match name {
        "count" => {
            if star {
                Ok(Value::Int(count_star_rows as i64))
            } else {
                Ok(Value::Int(vals.len() as i64))
            }
        }
        "collect" => Ok(Value::List(vals)),
        "sum" | "avg" | "min" | "max" => {
            if vals.is_empty() {
                return Ok(Value::Null);
            }
            if name == "sum" || name == "avg" {
                // numeric only
                let mut all_int = true;
                let mut isum: i128 = 0;
                let mut fsum = 0.0f64;
                for v in &vals {
                    match v {
                        Value::Int(i) => {
                            isum += *i as i128;
                            fsum += *i as f64;
                        }
                        Value::Float(f) => {
                            all_int = false;
                            fsum += *f;
                        }
                        other => {
                            return Err(EvalError::Type(format!(
                                "{name}() expects numbers, got {}",
                                type_name(other)
                            )));
                        }
                    }
                }
                if name == "avg" {
                    return Ok(Value::Float(fsum / vals.len() as f64));
                }
                if all_int {
                    if isum > i64::MAX as i128 || isum < i64::MIN as i128 {
                        return Err(EvalError::Overflow);
                    }
                    Ok(Value::Int(isum as i64))
                } else {
                    Ok(Value::Float(fsum))
                }
            } else {
                // min/max use the Cypher total order (works across types)
                let mut best = vals[0].clone();
                for v in &vals[1..] {
                    let take = match cypher_cmp(v, &best) {
                        std::cmp::Ordering::Less => name == "min",
                        std::cmp::Ordering::Greater => name == "max",
                        std::cmp::Ordering::Equal => false,
                    };
                    if take {
                        best = v.clone();
                    }
                }
                Ok(best)
            }
        }
        "percentilecont" | "percentiledisc" => {
            if vals.is_empty() {
                return Ok(Value::Null);
            }
            // percentile is the second argument, evaluated once per group
            let pexpr = args.get(1).ok_or_else(|| {
                EvalError::Type(format!("{name}() requires a percentile argument"))
            })?;
            let prow: &Binding = group.rows.first().unwrap_or(_env);
            let pv = eval(pexpr, prow, None, ctx)?;
            let p = match pv {
                Value::Null => return Ok(Value::Null),
                Value::Int(i) => i as f64,
                Value::Float(f) => f,
                other => {
                    return Err(EvalError::Type(format!(
                        "{name}() percentile must be a number, got {}",
                        type_name(&other)
                    )));
                }
            };
            if !(0.0..=1.0).contains(&p) {
                return Err(EvalError::Other(format!(
                    "{name}() percentile out of range [0,1]"
                )));
            }
            // sort ascending numerically; percentiles require numbers
            let mut sorted: Vec<&Value> = vals.iter().collect();
            sorted.sort_by(|a, b| {
                let fa = as_f64(a).unwrap_or(f64::NAN);
                let fb = as_f64(b).unwrap_or(f64::NAN);
                fa.partial_cmp(&fb).unwrap_or(std::cmp::Ordering::Equal)
            });
            if sorted.iter().any(|v| as_f64(v).is_none()) {
                let bad = sorted.iter().find(|v| as_f64(v).is_none()).unwrap();
                return Err(EvalError::Type(format!(
                    "{name}() expects numeric values, got {}",
                    type_name(bad)
                )));
            }
            let nums: Vec<f64> = sorted.iter().map(|v| as_f64(v).unwrap()).collect();
            let n = nums.len() as f64;
            if name == "percentiledisc" {
                // nearest-rank: element at ceil(p*n), 1-indexed
                let rank = (p * n).ceil().max(1.0) as usize;
                let idx = (rank - 1).min(sorted.len() - 1);
                return Ok(sorted[idx].clone());
            }
            // percentileCont: linear interpolation at p*(n-1)
            let pos = p * (n - 1.0);
            let lo = pos.floor() as usize;
            let hi = (lo + 1).min(nums.len() - 1);
            let frac = pos - lo as f64;
            Ok(Value::Float(nums[lo] + frac * (nums[hi] - nums[lo])))
        }
        "stdev" | "stdevp" => {
            if vals.is_empty() {
                return Ok(Value::Null);
            }
            let mut sum = 0.0f64;
            let mut sq = 0.0f64;
            let mut n = 0u64;
            for v in &vals {
                match as_f64(v) {
                    Some(f) => {
                        sum += f;
                        sq += f * f;
                        n += 1;
                    }
                    None => {
                        return Err(EvalError::Type(format!(
                            "{name}() expects numeric values, got {}",
                            type_name(v)
                        )));
                    }
                }
            }
            let nf = n as f64;
            let denom = if name == "stdev" { nf - 1.0 } else { nf };
            if denom <= 0.0 {
                return Ok(Value::Null);
            }
            let var = (sq - sum * sum / nf) / denom;
            Ok(Value::Float(var.max(0.0).sqrt()))
        }
        other => Err(EvalError::UnsupportedAggregate(other.to_string())),
    }
}
