//! Known-answer corpus: hand-written query pairs with expected verdicts.
//! False positives on the "equivalent" pairs are bugs.
use gainsay_core::{CheckConfig, Verdict, check};

fn cfg() -> CheckConfig {
    CheckConfig {
        trials: 300,
        seed: 7,
        max_nodes: 5,
        ..Default::default()
    }
}

fn assert_counterexample(name: &str, a: &str, b: &str) {
    let v = check(a, b, &cfg());
    assert!(
        v.is_counterexample(),
        "{name}: expected counterexample, got {v:?}"
    );
}

fn assert_no_diff(name: &str, a: &str, b: &str) {
    let v = check(a, b, &cfg());
    assert!(
        matches!(v, Verdict::NoDifferenceFound { .. }),
        "{name}: expected no-difference, got {v:?}"
    );
}

#[test]
fn direction_flip() {
    assert_counterexample(
        "direction",
        "MATCH (a:N)-[:R]->(b:N) RETURN a, b",
        "MATCH (a:N)<-[:R]-(b:N) RETURN a, b",
    );
}

#[test]
fn missing_distinct() {
    assert_counterexample(
        "distinct",
        "MATCH (a:N)-[:R]->(b:N) RETURN DISTINCT a.v",
        "MATCH (a:N)-[:R]->(b:N) RETURN a.v",
    );
}

#[test]
fn match_vs_optional_match() {
    // on graphs where some N has no outgoing R, OPTIONAL keeps the row
    assert_counterexample(
        "optional",
        "MATCH (n:N) OPTIONAL MATCH (n)-[:R]->(m:N) RETURN n.v, m.v",
        "MATCH (n:N) MATCH (n)-[:R]->(m:N) RETURN n.v, m.v",
    );
}

#[test]
fn wrong_aggregation_grouping() {
    assert_counterexample(
        "grouping",
        "MATCH (n:N) RETURN n.g, count(*)",
        "MATCH (n:N) RETURN count(*)",
    );
}

#[test]
fn null_in_where() {
    // n.v absent -> null; `n.v = 1` drops row, `n.v <> 1` also drops (null)
    assert_counterexample(
        "null-where",
        "MATCH (n:N) WHERE n.v = 1 RETURN n",
        "MATCH (n:N) WHERE NOT (n.v = 1) RETURN n",
    );
}

#[test]
fn relationship_uniqueness_difference() {
    // var-length *1..2 allows edge reuse rules differently than two hops?
    // use explicit: pattern requiring same rel twice is impossible, so
    // compare `*1..2` vs explicit two-hop with shared middle
    assert_counterexample(
        "uniqueness",
        "MATCH (a:N)-[:R*1..2]->(c:N) RETURN a, c",
        "MATCH (a:N)-[:R]->(b:N)-[:R]->(c:N) RETURN a, c",
    );
}

#[test]
fn count_star_vs_count_prop() {
    assert_counterexample(
        "count-null",
        "MATCH (n:N) RETURN count(*)",
        "MATCH (n:N) RETURN count(n.v)",
    );
}

#[test]
fn undirected_vs_directed() {
    assert_counterexample(
        "undirected",
        "MATCH (a:N)-[:R]-(b:N) RETURN a, b",
        "MATCH (a:N)-[:R]->(b:N) RETURN a, b",
    );
}

// ---- equivalent pairs: must NOT produce counterexamples ----

#[test]
fn equiv_reordered_and() {
    assert_no_diff(
        "and-order",
        "MATCH (n:N) WHERE n.v > 1 AND n.v < 10 RETURN n",
        "MATCH (n:N) WHERE n.v < 10 AND n.v > 1 RETURN n",
    );
}

#[test]
fn equiv_with_rename() {
    assert_no_diff(
        "rename",
        "MATCH (n:N) RETURN n.v AS x",
        "MATCH (m:N) RETURN m.v AS x",
    );
}

#[test]
fn equiv_count_forms() {
    assert_no_diff(
        "count-form",
        "MATCH (n:N) RETURN count(n)",
        "MATCH (n:N) RETURN count(*)",
    );
}

#[test]
fn equiv_optional_both_sides() {
    assert_no_diff(
        "optional-both",
        "MATCH (n:N) OPTIONAL MATCH (n)-[:R]->(m) RETURN n.v, m.v",
        "MATCH (n:N) OPTIONAL MATCH (n)-[:R]->(m) RETURN n.v, m.v",
    );
}

#[test]
fn equiv_arithmetic() {
    assert_no_diff(
        "arith",
        "MATCH (n:N) RETURN n.v + 1 * 2",
        "MATCH (n:N) RETURN n.v + (1 * 2)",
    );
}

#[test]
fn equiv_distinct_both() {
    assert_no_diff(
        "distinct-both",
        "MATCH (a:N)-[:R]->(b:N) RETURN DISTINCT a.v, b.v",
        "MATCH (a:N)-[:R]->(b:N) RETURN DISTINCT a.v, b.v",
    );
}
