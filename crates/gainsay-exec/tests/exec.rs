//! Executor semantics tests - the section-3 checklist from the spec.
use gainsay_exec::{ExecConfig, exec_query};
use gainsay_graph::{Graph, Value, parse_create_script};
use gainsay_parse::parse;

fn graph(script: &str) -> Graph {
    parse_create_script(script).expect("bad test graph")
}

fn run(q: &str, g: &Graph) -> gainsay_exec::ResultSet {
    let ast = parse(q).expect("bad query");
    exec_query(&ast, g, &ExecConfig::default()).expect("exec failed")
}

fn run_err(q: &str, g: &Graph) -> String {
    let ast = parse(q).expect("bad query");
    exec_query(&ast, g, &ExecConfig::default())
        .expect_err("expected error")
        .to_string()
}

fn int(v: i64) -> Value {
    Value::Int(v)
}

#[test]
fn simple_match_return() {
    let g = graph("CREATE (a:Person {name:'x'}), (b:Person {name:'y'})");
    let r = run("MATCH (n:Person) RETURN n.name ORDER BY n.name", &g);
    assert_eq!(r.rows.len(), 2);
    assert!(r.ordered);
}

#[test]
fn bag_semantics_duplicates_kept() {
    // two identical edges -> two rows without DISTINCT
    let g = graph("CREATE (a:N {v:1}), (b:N {v:1}), (a)-[:R]->(b), (a)-[:R]->(b)");
    let r = run("MATCH (x:N)-[:R]->(y:N) RETURN x.v, y.v", &g);
    assert_eq!(r.rows.len(), 2); // parallel edges => duplicate rows
    let r2 = run("MATCH (x:N)-[:R]->(y:N) RETURN DISTINCT x.v, y.v", &g);
    assert_eq!(r2.rows.len(), 1);
}

#[test]
fn three_valued_logic() {
    let g = graph("CREATE (a:N {v:1}), (b:N)"); // b.v absent -> null
    // null comparison -> row dropped
    let r = run("MATCH (n:N) WHERE n.v = 1 RETURN n", &g);
    assert_eq!(r.rows.len(), 1);
    // IS NULL finds the missing prop
    let r = run("MATCH (n:N) WHERE n.v IS NULL RETURN n", &g);
    assert_eq!(r.rows.len(), 1);
    // null = null is NULL not true -> still dropped by WHERE
    let r = run("MATCH (n:N) WHERE n.missing = n.also_missing RETURN n", &g);
    assert_eq!(r.rows.len(), 0);
    // OR with null: true OR null -> true
    let r = run("MATCH (n:N) WHERE n.v = 1 OR n.v > 5 RETURN n.v", &g);
    assert_eq!(r.rows.len(), 1);
}

#[test]
fn optional_match_nulls() {
    let g = graph("CREATE (a:N {v:1}), (b:N {v:2})");
    // b has no outgoing R edge
    let r = run(
        "MATCH (n:N) OPTIONAL MATCH (n)-[:R]->(m:N) RETURN n.v, m.v ORDER BY n.v",
        &g,
    );
    assert_eq!(r.rows.len(), 2);
    // both rows get a row; m.v null for both (no edges at all)
    assert!(r.rows.iter().all(|row| row[1].is_null()));
}

#[test]
fn direction_matters() {
    let g = graph("CREATE (a:N), (b:N), (a)-[:R]->(b)");
    let out = run("MATCH (x:N)-[:R]->(y:N) RETURN x, y", &g);
    assert_eq!(out.rows.len(), 1);
    let inn = run("MATCH (x:N)<-[:R]-(y:N) RETURN x, y", &g);
    assert_eq!(inn.rows.len(), 1);
    // x is the source in both cases of the pattern above
    assert_eq!(out.rows[0][0], inn.rows[0][1]);
    let und = run("MATCH (x:N)-[:R]-(y:N) RETURN x, y", &g);
    assert_eq!(und.rows.len(), 2); // both orientations
}

#[test]
fn relationship_uniqueness_per_match_clause() {
    // triangle: within one MATCH, a rel can't bind twice; across clauses it can
    let g = graph("CREATE (a:N), (b:N), (c:N), (a)-[:R]->(b), (b)-[:R]->(c), (a)-[:R]->(c)");
    // path of length 2 using distinct rels: several matches
    let r = run("MATCH (x:N)-[:R]->(y:N)-[:R]->(z:N) RETURN x, z", &g);
    assert!(!r.rows.is_empty());
    // same rel twice in one pattern must NOT match
    let r2 = run(
        "MATCH (x:N)-[r1:R]->(y:N), (y:N)-[r2:R]->(z:N) WHERE r1 = r2 RETURN x",
        &g,
    );
    assert_eq!(r2.rows.len(), 0); // uniqueness forbids r1=r2
}

#[test]
fn var_length_paths() {
    let g = graph("CREATE (a:N), (b:N), (c:N), (a)-[:R]->(b), (b)-[:R]->(c)");
    // *1..2 paths from every start node: a->b, a->c (len2), b->c = 3 rows
    let r = run("MATCH (a:N)-[:R*1..2]->(z:N) RETURN z", &g);
    assert_eq!(r.rows.len(), 3);
    // length() of path p
    let r2 = run("MATCH p = (a:N)-[:R*1..2]->(z:N) RETURN length(p)", &g);
    let mut lens: Vec<i64> = r2
        .rows
        .iter()
        .map(|row| match row[0] {
            Value::Int(i) => i,
            _ => panic!("expected int"),
        })
        .collect();
    lens.sort();
    assert_eq!(lens, vec![1, 1, 2]);
}

#[test]
fn unbounded_varlen_capped() {
    // cycle would explode unbounded; cap keeps it finite
    let g = graph("CREATE (a:N), (b:N), (a)-[:R]->(b), (b)-[:R]->(a)");
    let cfg = ExecConfig {
        max_varlen: 3,
        ..Default::default()
    };
    let ast = parse("MATCH (a:N)-[:R*]->(z:N) RETURN z").unwrap();
    let r = exec_query(&ast, &g, &cfg).unwrap();
    assert!(!r.rows.is_empty());
}

#[test]
fn aggregation_and_grouping() {
    let g = graph("CREATE (a:P {g:'x', v:1}), (b:P {g:'x', v:2}), (c:P {g:'y', v:10})");
    let r = run(
        "MATCH (n:P) RETURN n.g, count(*) AS c, sum(n.v) AS s ORDER BY n.g",
        &g,
    );
    assert_eq!(r.rows.len(), 2);
    // g='x': count 2, sum 3 ; g='y': count 1, sum 10
    assert_eq!(r.rows[0][1], int(2));
    assert_eq!(r.rows[0][2], int(3));
    assert_eq!(r.rows[1][1], int(1));
    assert_eq!(r.rows[1][2], int(10));
}

#[test]
fn count_skips_nulls_collect_skips_nulls() {
    let g = graph("CREATE (a:N {v:1}), (b:N)");
    let r = run("MATCH (n:N) RETURN count(n.v), count(*)", &g);
    assert_eq!(r.rows[0][0], int(1)); // n.v null for b -> skipped
    assert_eq!(r.rows[0][1], int(2));
    let r2 = run("MATCH (n:N) RETURN collect(n.v)", &g);
    match &r2.rows[0][0] {
        Value::List(xs) => assert_eq!(xs, &vec![int(1)]),
        other => panic!("expected list, got {other:?}"),
    }
}

#[test]
fn with_clause_and_unwind() {
    let g = graph("CREATE (a:N {v:1})");
    let r = run(
        "MATCH (n:N) WITH n.v AS x UNWIND [1, 2, x] AS i RETURN i ORDER BY i",
        &g,
    );
    assert_eq!(r.rows.len(), 3);
}

#[test]
fn order_by_limit_skip() {
    let g = graph("CREATE (a:N {v:3}), (b:N {v:1}), (c:N {v:2})");
    let r = run("MATCH (n:N) RETURN n.v ORDER BY n.v SKIP 1 LIMIT 1", &g);
    assert_eq!(r.rows.len(), 1);
    assert_eq!(r.rows[0][0], int(2));
    let rdesc = run("MATCH (n:N) RETURN n.v ORDER BY n.v DESC LIMIT 1", &g);
    assert_eq!(rdesc.rows[0][0], int(3));
}

#[test]
fn arithmetic_and_functions() {
    let g = graph("CREATE (a:N {v:7})");
    let r = run(
        "MATCH (n:N) RETURN n.v / 2 AS d, n.v % 4 AS m, size([1,2,3]) AS s, toString(n.v) AS t",
        &g,
    );
    assert_eq!(r.rows[0][0], int(3)); // int division truncates
    assert_eq!(r.rows[0][1], int(3));
    assert_eq!(r.rows[0][2], int(3));
    assert_eq!(r.rows[0][3], Value::Str("7".into()));
}

#[test]
fn arg_count_and_string_edge_cases() {
    let g = graph("CREATE (a:N {v:1})");
    // range() with wrong arg counts must error, not panic
    assert!(run_err("MATCH (n:N) RETURN range(5)", &g).contains("range()"));
    assert!(run_err("MATCH (n:N) RETURN range(1,2,3,4)", &g).contains("range()"));
    // substring() with a non-integer length must error, not panic
    assert!(run_err("MATCH (n:N) RETURN substring('abc', 0, 1.5)", &g).contains("substring()"));
    // ltrim/rtrim must only strip their own side
    let r = run(
        "MATCH (n:N) RETURN ltrim('  hi  ') AS l, rtrim('  hi  ') AS r, trim('  hi  ') AS t",
        &g,
    );
    assert_eq!(r.rows[0][0], Value::Str("hi  ".into()));
    assert_eq!(r.rows[0][1], Value::Str("  hi".into()));
    assert_eq!(r.rows[0][2], Value::Str("hi".into()));
}

#[test]
fn errors_are_typed() {
    let g = graph("CREATE (a:N {v:1})");
    assert!(run_err("MATCH (n:N) RETURN 1 / 0", &g).contains("division"));
    assert!(run_err("MATCH (n:N) RETURN n.v + 'x'", &g).contains("type"));
    // overflow
    let g2 = graph("CREATE (a:N {v:9223372036854775807})");
    assert!(run_err("MATCH (n:N) RETURN n.v + 1", &g2).contains("overflow"));
}

#[test]
fn empty_graph_no_rows() {
    let g = graph("");
    let r = run("MATCH (n:N) RETURN n", &g);
    assert_eq!(r.rows.len(), 0);
    // but aggregation still yields one row
    let r2 = run("MATCH (n:N) RETURN count(*)", &g);
    assert_eq!(r2.rows[0][0], int(0));
}

#[test]
fn case_and_string_preds() {
    let g = graph("CREATE (a:N {name:'Alice'}), (b:N {name:'bob'})");
    let r = run(
        "MATCH (n:N) RETURN CASE WHEN n.name STARTS WITH 'A' THEN 'upper' ELSE 'other' END AS c ORDER BY c",
        &g,
    );
    assert_eq!(r.rows.len(), 2);
    assert_eq!(r.rows[0][0], Value::Str("other".into()));
    assert_eq!(r.rows[1][0], Value::Str("upper".into()));
}

#[test]
fn multi_label_and_props_in_pattern() {
    let g = graph("CREATE (a:N:A2 {x:1}), (b:N {x:1}), (c:N:A2 {x:2})");
    let r = run("MATCH (n:N:A2 {x:1}) RETURN n", &g);
    assert_eq!(r.rows.len(), 1);
}

#[test]
fn path_functions() {
    let g = graph("CREATE (a:N), (b:N), (a)-[:R {w:5}]->(b)");
    let r = run(
        "MATCH p = (a:N)-[r:R]->(b:N) RETURN length(p), type(r), r.w",
        &g,
    );
    assert_eq!(r.rows.len(), 1);
    assert_eq!(r.rows[0][0], int(1));
    assert_eq!(r.rows[0][1], Value::Str("R".into()));
    assert_eq!(r.rows[0][2], int(5));
    let rn = run(
        "MATCH p = (a:N)-[r:R]->(b:N) RETURN nodes(p), relationships(p)",
        &g,
    );
    match &rn.rows[0][0] {
        Value::List(xs) => assert_eq!(xs.len(), 2),
        other => panic!("expected list, got {other:?}"),
    }
}
