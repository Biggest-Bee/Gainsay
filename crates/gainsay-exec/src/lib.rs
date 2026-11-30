//! Executor for the Gainsay openCypher subset: plan-free interpretation over
//! an in-memory property graph.
//!
//! Semantics implemented (see GAINSAY_PROJECT_SPEC.md section 3):
//! - bag semantics, DISTINCT, ORDER BY / SKIP / LIMIT
//! - three-valued logic (NULL propagates; WHERE keeps only `true`)
//! - relationship uniqueness within one MATCH clause
//! - OPTIONAL MATCH null-extension
//! - implicit grouping aggregation
//! - var-length paths `*m..n` with configurable cap for unbounded `*`
#![forbid(unsafe_code)]

mod eval;
mod exec;

use std::time::Duration;

pub use eval::EvalError;
pub use exec::ResultSet;

use gainsay_graph::Graph;
use gainsay_parse::Query;

/// Executor configuration.
#[derive(Clone, Debug)]
pub struct ExecConfig {
    /// Cap for unbounded var-length `*`. Reported via `ExecError` paths that
    /// exceed it are simply not enumerated (the cap truncates, per spec the
    /// cap hit is surfaced in stats by gainsay-core).
    pub max_varlen: u64,
    /// Maximum "steps" (expression evaluations + candidate expansions) before
    /// the query is aborted.
    pub step_budget: u64,
    /// Wall-clock timeout per query execution.
    pub timeout: Duration,
    /// Bound parameters for `$name` / `$1` references in the query.
    pub params: std::collections::BTreeMap<String, gainsay_graph::Value>,
}

impl Default for ExecConfig {
    fn default() -> Self {
        Self {
            max_varlen: 6,
            step_budget: 5_000_000,
            timeout: Duration::from_millis(500),
            params: std::collections::BTreeMap::new(),
        }
    }
}

/// Execute a parsed query on a graph, returning the result set.
///
/// Errors are typed: type errors, division by zero, overflow, budget/timeout
/// exhaustion, and unsupported constructs all surface as `ExecError` - a query
/// that errors where its pair does not is a real differential finding.
///
/// Write clauses (CREATE/MERGE/SET/DELETE) execute against a scratch clone;
/// the caller's graph is unchanged. Use `exec_query_mut` to persist writes.
pub fn exec_query(query: &Query, graph: &Graph, cfg: &ExecConfig) -> Result<ResultSet, ExecError> {
    exec::execute(query, graph, cfg)
}

/// Execute a parsed query, applying write clauses to `graph` in place.
pub fn exec_query_mut(
    query: &Query,
    graph: &mut Graph,
    cfg: &ExecConfig,
) -> Result<ResultSet, ExecError> {
    exec::execute_mut(query, graph, cfg)
}

/// Execute one statement of a graph-setup script (no RETURN required);
/// write clauses mutate `graph` in place.
pub fn exec_script(query: &Query, graph: &mut Graph, cfg: &ExecConfig) -> Result<(), ExecError> {
    exec::execute_script(query, graph, cfg)
}

/// Top-level execution failure.
#[derive(Clone, Debug, thiserror::Error)]
pub enum ExecError {
    #[error("evaluation error: {0}")]
    Eval(#[from] EvalError),
    #[error("unsupported: {0}")]
    Unsupported(String),
    #[error("query must end with RETURN or WITH")]
    NoProjection,
}
