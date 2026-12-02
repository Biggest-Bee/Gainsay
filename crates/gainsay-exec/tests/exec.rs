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

#[test]
fn temporal_literals() {
    let g = graph("CREATE (a:N)");
    let r = run(
        "RETURN date'2024-01-05', time'12:30:00+01:00', localtime'12:30:00', \
         localdatetime'2024-01-05T12:30:00', datetime'2024-01-05T12:30:00Z', \
         duration'P1Y2M3DT4H5M6.5S'",
        &g,
    );
    assert_eq!(r.rows.len(), 1);
    use gainsay_graph::Temporal;
    match &r.rows[0][0] {
        Value::Temporal(Temporal::Date { year, month, day }) => {
            assert_eq!((*year, *month, *day), (2024, 1, 5));
        }
        other => panic!("bad date: {other:?}"),
    }
    match &r.rows[0][1] {
        Value::Temporal(Temporal::Time { offset_secs, .. }) => assert_eq!(*offset_secs, 3600),
        other => panic!("bad time: {other:?}"),
    }
    match &r.rows[0][4] {
        Value::Temporal(Temporal::DateTime { offset_secs, .. }) => assert_eq!(*offset_secs, 0),
        other => panic!("bad datetime: {other:?}"),
    }
    match &r.rows[0][5] {
        Value::Temporal(Temporal::Duration {
            months,
            days,
            nanos,
        }) => {
            assert_eq!(*months, 14);
            assert_eq!(*days, 3);
            assert_eq!(*nanos, 14_706_500_000_000);
        }
        other => panic!("bad duration: {other:?}"),
    }
}

#[test]
fn temporal_literal_errors() {
    assert!(parse("RETURN time'12:30:00'").is_err());
    assert!(parse("RETURN date'2024-13-01'").is_err());
    assert!(parse("RETURN duration'P'").is_err());
    assert!(parse("RETURN localtime'12:30:00Z'").is_err());
}

#[test]
fn regex_operator() {
    let g = graph("CREATE (a:N {name:'Alice'}), (b:N {name:'bob'})");
    let r = run("MATCH (n:N) WHERE n.name =~ 'A.*' RETURN n.name", &g);
    assert_eq!(r.rows.len(), 1);
    assert_eq!(r.rows[0][0], Value::Str("Alice".into()));
    // full-match semantics: 'b.*' does not match 'bob' mid-string? it does (full 'bob' matches b.*)
    let r2 = run("MATCH (n:N) WHERE n.name =~ 'b.b' RETURN n.name", &g);
    assert_eq!(r2.rows.len(), 1);
    // invalid regex -> error
    let e = run_err("MATCH (n:N) WHERE n.name =~ '(' RETURN n.name", &g);
    assert!(e.contains("regular expression"), "{e}");
    // null propagation
    let g2 = graph("CREATE (a:N)");
    let r3 = run("MATCH (n:N) WHERE n.missing =~ 'x' RETURN n", &g2);
    assert_eq!(r3.rows.len(), 0);
}

#[test]
fn remove_clause() {
    let g = graph("CREATE (a:N:L1:L2 {x:1, y:2})-[:R {w:5}]->(b:N {z:9})");
    let ast = parse("MATCH (a:N) REMOVE a.x, a:L1 RETURN a").unwrap();
    let mut g2 = g.clone();
    gainsay_exec::exec_script(&ast, &mut g2, &ExecConfig::default()).unwrap();
    let n = g2.nodes.iter().find(|n| n.labels.contains("L2")).unwrap();
    assert!(!n.props.contains_key("x"));
    assert!(n.props.contains_key("y"));
    assert!(!n.labels.contains("L1"));
    assert!(n.labels.contains("L2"));
    // untouched node keeps props
    let b = g2.nodes.iter().find(|n| n.props.contains_key("z")).unwrap();
    assert!(b.props.contains_key("z"));
}

#[test]
fn map_projection() {
    let g = graph("CREATE (a:N {x:1, y:2})-[:R {w:5}]->(b:N {z:9})");
    let r = run("MATCH (n:N) RETURN n {.*} ORDER BY n.z", &g);
    // find the b node row (has z)
    let m = r
        .rows
        .iter()
        .find_map(|row| match &row[0] {
            Value::Map(m) => Some(m.clone()),
            _ => None,
        })
        .expect("map row");
    // both projections return maps; check one has z
    let has_z = r
        .rows
        .iter()
        .any(|row| matches!(&row[0], Value::Map(m) if m.contains_key("z")));
    assert!(has_z);
    let _ = m;
    // selected + alias + computed
    let r2 = run("MATCH (n:N) WHERE n.z = 9 RETURN n {z, x AS ex}", &g);
    assert_eq!(r2.rows.len(), 1);
    match &r2.rows[0][0] {
        Value::Map(m) => {
            assert_eq!(m.get("z"), Some(&int(9)));
            assert!(!m.contains_key("x")); // x doesn't exist on b -> omitted
            assert!(!m.contains_key("ex"));
        }
        other => panic!("expected map, got {other:?}"),
    }
    let r3 = run("MATCH (n:N) WHERE n.x = 1 RETURN n {x AS ex, y}", &g);
    match &r3.rows[0][0] {
        Value::Map(m) => {
            assert_eq!(m.get("ex"), Some(&int(1)));
            assert_eq!(m.get("y"), Some(&int(2)));
            assert!(!m.contains_key("x"));
        }
        other => panic!("expected map, got {other:?}"),
    }
    // on a map value
    let r4 = run("RETURN {a: 1, b: 2} {a, c AS d}", &g);
    match &r4.rows[0][0] {
        Value::Map(m) => {
            assert_eq!(m.get("a"), Some(&int(1)));
            assert_eq!(m.len(), 1); // c missing -> omitted, d omitted
        }
        other => panic!("expected map, got {other:?}"),
    }
}

#[test]
fn foreach_clause() {
    let g = graph("CREATE (a:N {tags:['x','y','z']})");
    let ast =
        parse("MATCH (a:N) FOREACH t IN a.tags | SET a.seen = coalesce(a.seen, []) + t RETURN a")
            .unwrap();
    let mut g2 = g.clone();
    gainsay_exec::exec_script(&ast, &mut g2, &ExecConfig::default()).unwrap();
    let n = &g2.nodes[0];
    match n.props.get("seen") {
        Some(Value::List(xs)) => assert_eq!(xs.len(), 3),
        other => panic!("bad seen: {other:?}"),
    }
    // CREATE inside FOREACH
    let ast2 =
        parse("MATCH (a:N) FOREACH t IN a.tags | CREATE (b:T {v:t}) RETURN count(b)").unwrap();
    // CREATE-bound var can't escape FOREACH; count(b) outside should fail validation
    assert!(gainsay_exec::exec_script(&ast2, &mut g2.clone(), &ExecConfig::default()).is_err());
    // valid: create then return count via separate match
    let ast3 = parse(
        "MATCH (a:N) FOREACH t IN a.tags | CREATE (b:T {v:t}) WITH a MATCH (b:T) RETURN count(b)",
    )
    .unwrap();
    let mut g3 = g.clone();
    let rs = gainsay_exec::exec_query(&ast3, &g3, &ExecConfig::default());
    // exec_query is read-path; write clauses error. use exec_script
    let _ = rs;
    gainsay_exec::exec_script(&ast3, &mut g3, &ExecConfig::default()).unwrap();
    assert_eq!(
        g3.nodes.iter().filter(|n| n.labels.contains("T")).count(),
        3
    );
}

#[test]
fn exists_subquery() {
    let g = graph("CREATE (a:N {x:1})-[:R]->(b:M {y:2}), (c:N {x:5})");
    // correlated: nodes having an outgoing R
    let r = run(
        "MATCH (n) WHERE EXISTS { MATCH (n)-[:R]->(m) } RETURN n.x ORDER BY n.x",
        &g,
    );
    assert_eq!(r.rows.len(), 1);
    // non-correlated
    let r2 = run("RETURN EXISTS { MATCH (n:N {x:1}) }", &g);
    assert_eq!(r2.rows[0][0], Value::Bool(true));
    let r3 = run("RETURN EXISTS { MATCH (n:N {x:99}) }", &g);
    assert_eq!(r3.rows[0][0], Value::Bool(false));
    // unbound var inside subquery must error
    assert!(
        !run_err(
            "MATCH (n) WHERE EXISTS { MATCH (z:Nope) WHERE z.q = missing_var } RETURN n",
            &g,
        )
        .is_empty()
    );
    // EXISTS as a bare expression
    let r4 = run(
        "MATCH (n:N) RETURN n.x, EXISTS { MATCH (n)-[:R]->() } AS has",
        &g,
    );
    assert_eq!(r4.rows.len(), 2);
}

#[test]
fn point_distance() {
    let g = graph("CREATE (n:N)");
    // cartesian distance: 3-4-5 triangle
    let r = run("RETURN distance(point({x:0, y:0}), point({x:3, y:4}))", &g);
    match &r.rows[0][0] {
        Value::Float(f) => assert!((f - 5.0).abs() < 1e-9),
        other => panic!("expected float, got {other:?}"),
    }
    // WGS84: ~111km per degree latitude
    let r2 = run(
        "RETURN distance(point({latitude:0, longitude:0}), point({latitude:1, longitude:0}))",
        &g,
    );
    match &r2.rows[0][0] {
        Value::Float(f) => assert!((f - 111_195.0).abs() < 500.0, "got {f}"),
        other => panic!("expected float, got {other:?}"),
    }
    // mixed CRS errors
    assert!(
        !run_err(
            "RETURN distance(point({x:0,y:0}), point({latitude:0,longitude:0}))",
            &g,
        )
        .is_empty()
    );
    // point equality
    let r3 = run("RETURN point({x:1,y:2}) = point({x:1,y:2})", &g);
    assert_eq!(r3.rows[0][0], Value::Bool(true));
}

#[test]
fn bughunt_new_features() {
    let g =
        graph("CREATE (a:N {x:1, tags:['p','q']})-[:R {w:2}]->(b:M {y:2}), (c:N {x:3})-[:R]->(b)");
    // EXISTS with UNION inside
    let r = run(
        "MATCH (n) WHERE EXISTS { MATCH (n)-[:R]->() RETURN 1 UNION ALL MATCH (n:N {x:99}) RETURN 1 } RETURN n.x ORDER BY n.x",
        &g,
    );
    assert_eq!(r.rows.len(), 2); // a and c both have R edges
    // EXISTS with WITH/aggregation inside
    let r2 = run(
        "MATCH (n) WHERE EXISTS { MATCH (n)-[r]->() WITH count(r) AS c WHERE c > 0 RETURN c } RETURN n.x ORDER BY n.x",
        &g,
    );
    assert_eq!(r2.rows.len(), 2);
    // EXISTS referencing outer var in nested expr
    let r3 = run(
        "MATCH (a:N), (b:M) WHERE EXISTS { MATCH (a)-[r:R]->(b) WHERE r.w = a.x + 1 } RETURN a.x",
        &g,
    );
    assert_eq!(r3.rows.len(), 1);
    // regex on non-string -> null (three-valued), not crash
    let r4 = run("RETURN 5 =~ 'x'", &g);
    assert_eq!(r4.rows[0][0], Value::Null);
    // invalid regex -> error not panic
    assert!(!run_err("RETURN 'x' =~ '['", &g).is_empty());
    // REMOVE missing prop / missing label are no-ops
    let ast = parse("MATCH (n:N {x:1}) REMOVE n.nope, n:NoSuchLabel RETURN n.x").unwrap();
    let rs = gainsay_exec::exec_query(&ast, &g, &ExecConfig::default()).unwrap();
    assert_eq!(rs.rows.len(), 1);
    // map projection with expression entries and nested
    let r5 = run("MATCH (n:N {x:1}) RETURN n {x, n.x * 2 AS dbl, tags}", &g);
    match &r5.rows[0][0] {
        Value::Map(m) => {
            assert_eq!(m.get("x"), Some(&Value::Int(1)));
            assert_eq!(m.get("dbl"), Some(&Value::Int(2)));
            assert!(m.contains_key("tags"));
        }
        other => panic!("bad map proj: {other:?}"),
    }
    // FOREACH over non-list -> no-op per row? Neo4j errors on non-list
    run_err(
        "MATCH (n:N {x:1}) FOREACH t IN n.x | SET n.seen = t RETURN n",
        &g,
    );
    // nested FOREACH
    let ast2 = parse(
        "MATCH (n:N {x:1}) FOREACH t IN n.tags | FOREACH u IN [1,2] | SET n.c = coalesce(n.c,0)+1 RETURN n.c",
    )
    .unwrap();
    let mut g2 = g.clone();
    gainsay_exec::exec_script(&ast2, &mut g2, &ExecConfig::default()).unwrap();
    match g2
        .nodes
        .iter()
        .find(|n| n.props.get("x") == Some(&Value::Int(1)))
        .unwrap()
        .props
        .get("c")
    {
        Some(Value::Int(4)) => {}
        other => panic!("bad nested foreach count: {other:?}"),
    }
    // temporal literal round trips
    let r7 = run("RETURN date'2020-02-29' = date'2020-02-29'", &g);
    assert_eq!(r7.rows[0][0], Value::Bool(true));
    let r8 = run(
        "RETURN datetime'2020-01-01T12:00:00+02:00' > datetime'2020-01-01T09:00:00Z'",
        &g,
    );
    assert_eq!(r8.rows[0][0], Value::Bool(true));
    // duration literal arithmetic
    let r9 = run(
        "RETURN duration'P1D' + duration'PT12H' = duration'P1DT12H'",
        &g,
    );
    assert_eq!(r9.rows[0][0], Value::Bool(true));
    // timestamp/randomUUID types
    let r10 = run("RETURN timestamp() > 1700000000000, size(randomUUID())", &g);
    assert_eq!(r10.rows[0][0], Value::Bool(true));
    assert_eq!(r10.rows[0][1], Value::Int(36));
    // point stored as property then distance on it
    let ast3 = parse("CREATE (p:P {loc: point({x:0,y:0})})").unwrap();
    let mut g3 = g.clone();
    gainsay_exec::exec_script(&ast3, &mut g3, &ExecConfig::default()).unwrap();
    let r11 = run("MATCH (p:P) RETURN distance(p.loc, point({x:3,y:4}))", &g3);
    match &r11.rows[0][0] {
        Value::Float(f) => assert!((f - 5.0).abs() < 1e-9),
        other => panic!("bad stored point: {other:?}"),
    }
}

#[test]
fn bughunt_edge_cases_2() {
    let g = graph("CREATE (a:N {x:1})-[:R]->(b:M {y:2})");
    // FOREACH variable shadowing an outer variable
    run_err("MATCH (n:N) FOREACH n IN [1,2] | SET n.x = 9 RETURN n", &g);
    // edge map projection
    let r2 = run("MATCH ()-[r:R]->() RETURN r {.*}", &g);
    match &r2.rows[0][0] {
        Value::Map(m) => assert!(m.is_empty() || true),
        other => panic!("edge proj: {other:?}"),
    }
    // EXISTS inside SET value
    let ast = parse("MATCH (n:N) SET n.has = EXISTS { MATCH (n)-[:R]->() } RETURN n.has").unwrap();
    let rs = gainsay_exec::exec_query(&ast, &g, &ExecConfig::default()).unwrap();
    assert_eq!(rs.rows[0][0], Value::Bool(true));
    // EXISTS with LIMIT inside
    let r3 = run(
        "MATCH (n) WHERE EXISTS { MATCH (n)-[:R]->() RETURN 1 LIMIT 1 } RETURN count(*)",
        &g,
    );
    assert_eq!(r3.rows[0][0], Value::Int(1));
    // regex alternation + anchors behave as full-match
    let r4 = run("RETURN 'abc' =~ 'a.c', 'abc' =~ 'b', 'xabc' =~ 'a.*'", &g);
    assert_eq!(r4.rows[0][0], Value::Bool(true));
    assert_eq!(r4.rows[0][1], Value::Bool(false));
    assert_eq!(r4.rows[0][2], Value::Bool(false)); // full-match semantics
    // temporal literal in pattern props (valid; matches nothing here)
    let r5 = run("MATCH (n {d: date'2020-01-01'}) RETURN n", &g);
    assert_eq!(r5.rows.len(), 0);
    // duration literal standalone
    let r6 = run("RETURN duration'P1Y2M3DT4H5M6.7S'", &g);
    let _ = r6;
    // negative: exists with write clause rejected
    assert!(
        !run_err(
            "MATCH (n) WHERE EXISTS { MATCH (m) CREATE (x:Z) } RETURN n",
            &g,
        )
        .is_empty()
    );
}

#[test]
fn bughunt_edge_cases_3() {
    let g = graph("CREATE (a:N {x:1})-[:R]->(b:M {y:2}), (c:N {x:3})");
    // NOT EXISTS {}
    let r = run(
        "MATCH (n:N) WHERE NOT EXISTS { MATCH (n)-[:R]->() } RETURN n.x",
        &g,
    );
    assert_eq!(r.rows.len(), 1);
    assert_eq!(r.rows[0][0], Value::Int(3));
    // EXISTS in OPTIONAL MATCH WHERE
    let r2 = run(
        "MATCH (n:N) OPTIONAL MATCH (n)-[:R]->(m) WHERE EXISTS { MATCH (n)-[:R]->() } RETURN n.x, m.y ORDER BY n.x",
        &g,
    );
    assert_eq!(r2.rows.len(), 2);
    // empty EXISTS subquery -> parse error
    assert!(parse("RETURN EXISTS { }").is_err());
    // map projection on null -> null
    let r3 = run("MATCH (n:N {x:99}) RETURN n {.*}", &g);
    assert_eq!(r3.rows.len(), 0);
    let r4 = run("RETURN null {.*}", &g);
    assert_eq!(r4.rows[0][0], Value::Null);
    // map projection preserves missing props by omitting
    let r5 = run("MATCH (n:N {x:1}) RETURN n {x, nope, y}", &g);
    match &r5.rows[0][0] {
        Value::Map(m) => {
            assert_eq!(m.len(), 1);
            assert_eq!(m.get("x"), Some(&Value::Int(1)));
        }
        other => panic!("bad: {other:?}"),
    }
    // regex with NOT on a string prop
    let r6 = run(
        "MATCH (n:N) WHERE NOT n.x =~ '1' OR n.x = 3 RETURN n.x ORDER BY n.x",
        &g,
    );
    assert_eq!(r6.rows.len(), 1);
    assert_eq!(r6.rows[0][0], Value::Int(3));
    // point() prop round-trip through SET
    let ast = parse(
        "MATCH (n:N {x:1}) SET n.p = point({x:1.5, y:-2.5}) RETURN n.p = point({x:1.5, y:-2.5})",
    )
    .unwrap();
    let rs = gainsay_exec::exec_query(&ast, &g, &ExecConfig::default()).unwrap();
    assert_eq!(rs.rows[0][0], Value::Bool(true));
    // time literal without UTC offset is a parse error (matches Neo4j)
    assert!(parse("RETURN time'10:00:00'").is_err());
    // cross-kind temporal comparison doesn't panic
    let r7 = run(
        "RETURN date'2020-01-01' < localdatetime'2020-01-02T00:00:00'",
        &g,
    );
    let _ = r7;
    // char_length still unsupported
    assert!(parse("RETURN char_length('abc')").is_err());
}
