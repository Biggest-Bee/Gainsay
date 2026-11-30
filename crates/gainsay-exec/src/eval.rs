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
}

impl<'a> Ctx<'a> {
    pub fn new(graph: &'a Graph, cfg: &'a ExecConfig) -> Self {
        Self {
            graph,
            cfg,
            deadline: Instant::now() + cfg.timeout,
            steps: 0,
        }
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
        Value::Node(_) => "node",
        Value::Edge(_) => "relationship",
        Value::Path(_) => "path",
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
        (Node(x), Node(y)) => x == y,
        (Edge(x), Edge(y)) => x == y,
        (Path(x), Path(y)) => x == y,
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
            Value::Node(_) => 0,
            Value::Edge(_) => 1,
            Value::List(_) => 2,
            Value::Path(_) => 3,
            Value::Str(_) => 4,
            Value::Bool(_) => 5,
            Value::Int(_) | Value::Float(_) => 6,
            Value::Null => 7,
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
            (Value::Node(x), Value::Node(y)) => x.cmp(y),
            (Value::Edge(x), Value::Edge(y)) => x.cmp(y),
            (Value::Path(x), Value::Path(y)) => x.cmp(y),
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
        // different types: NULL, not an error (TCK Comparison2)
        _ => return Ok(None),
    };
    Ok(Some(ord))
}

/// Kleene AND/OR/XOR/NOT over Option<bool> (None = NULL).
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
const AGGREGATES: &[&str] = &["count", "sum", "avg", "min", "max", "collect"];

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
        ExprKind::Prop { base, .. } => contains_aggregate(base),
        ExprKind::Index { base, idx } => contains_aggregate(base) || contains_aggregate(idx),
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
        ExprKind::Lit(v) => Ok(v.clone()),
        ExprKind::List(items) => {
            let mut out = Vec::with_capacity(items.len());
            for it in items {
                out.push(eval(it, env, group, ctx)?);
            }
            Ok(Value::List(out))
        }
        ExprKind::Var(name) => env
            .get(name)
            .cloned()
            .ok_or_else(|| EvalError::UnboundVar(name.clone())),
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
            let mut saw_null = needle.is_null();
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

fn prop_access(base: &Value, key: &str, graph: &Graph) -> Result<Value, EvalError> {
    match base {
        Value::Null => Ok(Value::Null),
        Value::Node(id) => Ok(graph
            .node(*id)
            .and_then(|n| n.props.get(key).cloned())
            .unwrap_or(Value::Null)),
        Value::Edge(id) => Ok(graph
            .edge(*id)
            .and_then(|e| e.props.get(key).cloned())
            .unwrap_or(Value::Null)),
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
            let node = graph.node(*id);
            let ok = node.is_some_and(|n| labels.iter().all(|l| n.labels.contains(l)));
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
        (Value::Node(_), Value::Str(k)) | (Value::Edge(_), Value::Str(k)) => {
            prop_access(base, k, graph)
        }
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
    match lname.as_str() {
        "count" | "sum" | "avg" | "min" | "max" | "collect" => {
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
                Value::Node(id) => match ctx.graph.node(id) {
                    Some(n) => Ok(Value::List(
                        n.labels.iter().cloned().map(Value::Str).collect(),
                    )),
                    None => Err(EvalError::Other(format!("node {id} not found"))),
                },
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
        _ => Err(EvalError::UnsupportedFunction(name.to_string())),
    }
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
        other => Err(EvalError::Type(format!(
            "toString cannot stringify {}",
            type_name(other)
        ))),
    }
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
    if is_aggregate_name(&lname) {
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
        other => Err(EvalError::UnsupportedAggregate(other.to_string())),
    }
}
