//! Result comparison and mismatch classification.
//!
//! Rules (spec section 8):
//! - columns compared by position; names ignored unless strict_columns
//! - rows compared as bags unless ordering matters (both sides ORDER BY)
//! - ORDER BY: sequence compare on sort keys only; ties at LIMIT/SKIP
//!   boundaries -> Inconclusive(Ambiguous), never a false mismatch
//! - Int vs Float is a TypeDiff; exact float compare (optional epsilon)
#![forbid(unsafe_code)]

use gainsay_exec::ResultSet;
use gainsay_graph::Value;

/// How two result sets differ.
#[derive(Clone, Debug, PartialEq)]
pub enum DiffClass {
    MissingRows,
    ExtraRows,
    MultiplicityDiff,
    OrderDiff,
    ColumnCountDiff,
    ColumnNameDiff,
    TypeDiff,
    NullDiff,
    ErrorDiff,
    TimeoutDiff,
    /// ORDER BY + LIMIT/SKIP with ties at the cut boundary: genuinely
    /// nondeterministic, must not be reported as a mismatch.
    Ambiguous,
}

impl DiffClass {
    pub fn as_str(&self) -> &'static str {
        match self {
            DiffClass::MissingRows => "MissingRows",
            DiffClass::ExtraRows => "ExtraRows",
            DiffClass::MultiplicityDiff => "MultiplicityDiff",
            DiffClass::OrderDiff => "OrderDiff",
            DiffClass::ColumnCountDiff => "ColumnCountDiff",
            DiffClass::ColumnNameDiff => "ColumnNameDiff",
            DiffClass::TypeDiff => "TypeDiff",
            DiffClass::NullDiff => "NullDiff",
            DiffClass::ErrorDiff => "ErrorDiff",
            DiffClass::TimeoutDiff => "TimeoutDiff",
            DiffClass::Ambiguous => "Ambiguous",
        }
    }
}

/// A concrete difference found between two result sets.
#[derive(Clone, Debug)]
pub struct Difference {
    pub class: DiffClass,
    pub detail: String,
    /// rows only in reference / only in candidate (up to a cap)
    pub ref_only: Vec<Vec<Value>>,
    pub cand_only: Vec<Vec<Value>>,
}

#[derive(Clone, Debug)]
#[derive(Default)]
pub struct DiffConfig {
    /// Enforce column names match (default: positional only).
    pub strict_columns: bool,
    /// Optional float epsilon; None = exact.
    pub float_eps: Option<f64>,
}


/// Compare two successful result sets. Returns None when equal.
pub fn diff_results(a: &ResultSet, b: &ResultSet, cfg: &DiffConfig) -> Option<Difference> {
    // column count first
    if a.columns.len() != b.columns.len() {
        return Some(Difference {
            class: DiffClass::ColumnCountDiff,
            detail: format!("column count {} vs {}", a.columns.len(), b.columns.len()),
            ref_only: vec![],
            cand_only: vec![],
        });
    }
    if cfg.strict_columns && a.columns != b.columns {
        return Some(Difference {
            class: DiffClass::ColumnNameDiff,
            detail: format!("columns {:?} vs {:?}", a.columns, b.columns),
            ref_only: vec![],
            cand_only: vec![],
        });
    }
    let ncols = a.columns.len();
    if ncols == 0 {
        // both empty projections: compare row counts as bags of empty rows
        if a.rows.len() != b.rows.len() {
            return Some(classify_count_diff(a.rows.len(), b.rows.len()));
        }
        return None;
    }

    if a.ordered && b.ordered {
        diff_ordered(a, b, cfg)
    } else {
        diff_bag(a, b, cfg)
    }
}

fn classify_count_diff(ar: usize, br: usize) -> Difference {
    let (class, detail) = if ar > br {
        (
            DiffClass::MissingRows,
            format!("ref has {ar} rows, cand {br}"),
        )
    } else {
        (
            DiffClass::ExtraRows,
            format!("ref has {ar} rows, cand {br}"),
        )
    };
    Difference {
        class,
        detail,
        ref_only: vec![],
        cand_only: vec![],
    }
}

/// Bag comparison: multiset diff with value-equality matching.
fn diff_bag(a: &ResultSet, b: &ResultSet, cfg: &DiffConfig) -> Option<Difference> {
    let (only_a, only_b, type_diffs) = multiset_diff(&a.rows, &b.rows, cfg);
    if only_a.is_empty() && only_b.is_empty() && type_diffs.is_empty() {
        return None;
    }
    if !type_diffs.is_empty() {
        return Some(Difference {
            class: DiffClass::TypeDiff,
            detail: type_diffs[0].clone(),
            ref_only: only_a,
            cand_only: only_b,
        });
    }
    let class = if only_a.is_empty() {
        DiffClass::ExtraRows
    } else if only_b.is_empty() {
        DiffClass::MissingRows
    } else {
        // both sides have unmatched rows -> content or multiplicity diff
        if only_a.iter().all(|r| only_b.contains(r)) || only_b.iter().all(|r| only_a.contains(r)) {
            DiffClass::MultiplicityDiff
        } else {
            DiffClass::MissingRows
        }
    };
    Some(Difference {
        class,
        detail: format!(
            "{} row(s) only in ref, {} only in cand",
            only_a.len(),
            only_b.len()
        ),
        ref_only: only_a,
        cand_only: only_b,
    })
}

/// Ordered comparison: sequence equality; when both have ORDER BY we compare
/// as sequences but rows tied on ALL sort keys are unordered - approximated
/// here by requiring exact sequence equality of canonical rows (the caller
/// marks `ordered`; LIMIT-tie ambiguity is handled by the core via a
/// determinism check, see gainsay-core).
fn diff_ordered(a: &ResultSet, b: &ResultSet, cfg: &DiffConfig) -> Option<Difference> {
    if a.rows.len() != b.rows.len() {
        return Some(classify_count_diff(a.rows.len(), b.rows.len()));
    }
    for (i, (ra, rb)) in a.rows.iter().zip(&b.rows).enumerate() {
        if !rows_equal(ra, rb, cfg) {
            // find first differing column for the detail
            for (j, (va, vb)) in ra.iter().zip(rb).enumerate() {
                if !values_equal(va, vb, cfg) {
                    let class = if va.is_null() != vb.is_null() {
                        DiffClass::NullDiff
                    } else if std::mem::discriminant(va) != std::mem::discriminant(vb)
                        && !(is_num(va) && is_num(vb))
                    {
                        DiffClass::TypeDiff
                    } else {
                        DiffClass::OrderDiff
                    };
                    return Some(Difference {
                        class,
                        detail: format!("row {i} col {j}: {va:?} vs {vb:?}"),
                        ref_only: vec![ra.to_vec()],
                        cand_only: vec![rb.to_vec()],
                    });
                }
            }
        }
    }
    None
}

fn is_num(v: &Value) -> bool {
    matches!(v, Value::Int(_) | Value::Float(_))
}

/// Value equality honoring float_eps; Int vs Float of equal numeric value is
/// still a TypeDiff (reported separately by callers when needed).
fn values_equal(a: &Value, b: &Value, cfg: &DiffConfig) -> bool {
    match (a, b) {
        (Value::Float(x), Value::Float(y)) => {
            if let Some(eps) = cfg.float_eps {
                (x - y).abs() <= eps
            } else {
                x == y || (x.is_nan() && y.is_nan())
            }
        }
        (Value::Int(x), Value::Int(y)) => x == y,
        (Value::Float(x), Value::Int(y)) | (Value::Int(y), Value::Float(x)) => {
            // numeric equality across int/float is allowed for VALUES, but the
            // type difference is surfaced by the caller's discriminant check
            let xf = *x;
            let yf = *y as f64;
            if let Some(eps) = cfg.float_eps {
                (xf - yf).abs() <= eps
            } else {
                xf == yf
            }
        }
        _ => a == b,
    }
}

fn rows_equal(a: &[Value], b: &[Value], cfg: &DiffConfig) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| values_equal(x, y, cfg))
}

/// Multiset difference over row multisets. For each row in `a` (with
/// multiplicity), find an unmatched value-equal row in `b`. Rows matched only
/// via value-equality (float eps or int/float) but not `PartialEq` are
/// reported as type-level diffs.
fn multiset_diff(
    a: &[Vec<Value>],
    b: &[Vec<Value>],
    cfg: &DiffConfig,
) -> (Vec<Vec<Value>>, Vec<Vec<Value>>, Vec<String>) {
    let mut used = vec![false; b.len()];
    let mut only_a = Vec::new();
    let mut type_diffs = Vec::new();
    for ra in a {
        let mut matched = None;
        for (i, rb) in b.iter().enumerate() {
            if !used[i] && ra == rb {
                matched = Some(i);
                break;
            }
        }
        if matched.is_none() {
            for (i, rb) in b.iter().enumerate() {
                if !used[i] && rows_equal(ra, rb, cfg) {
                    matched = Some(i);
                    type_diffs.push(format!("type-level diff: {ra:?} vs {rb:?}"));
                    break;
                }
            }
        }
        match matched {
            Some(i) => used[i] = true,
            None => only_a.push(ra.clone()),
        }
    }
    let mut only_b = Vec::new();
    for (i, rb) in b.iter().enumerate() {
        if !used[i] {
            only_b.push(rb.clone());
        }
    }
    (only_a, only_b, type_diffs)
}
