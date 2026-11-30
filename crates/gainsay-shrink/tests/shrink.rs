//! Shrinker tests: determinism, same-class enforcement, size reduction.
use gainsay_graph::{Graph, Value, parse_create_script};
use gainsay_shrink::shrink_graph;

fn g(script: &str) -> Graph {
    parse_create_script(script).unwrap()
}

#[test]
fn shrinks_to_minimal() {
    let graph = g("CREATE (a:N {v:1}), (b:N {v:2}), (c:N {v:3}), (a)-[:R]->(b), (b)-[:R]->(c)");
    let pred = |gg: &Graph| {
        if gg.node_count() > 1 {
            Some("MissingRows".to_string())
        } else {
            None
        }
    };
    let out = shrink_graph(&graph, "MissingRows", &pred);
    assert_eq!(out.node_count(), 2);
    assert!(out.edge_count() <= 1);
}

#[test]
fn deterministic() {
    let graph = g(
        "CREATE (a:N {v:1}), (b:N {v:2}), (c:N {v:3}), (a)-[:R {w:9}]->(b), (b)-[:R]->(c), (a)-[:S]->(c)",
    );
    let pred = |gg: &Graph| {
        if gg.node_count() + gg.edge_count() > 2 {
            Some("X".to_string())
        } else {
            None
        }
    };
    let a = shrink_graph(&graph, "X", &pred);
    let b = shrink_graph(&graph, "X", &pred);
    assert_eq!(a, b);
}

#[test]
fn same_class_enforced() {
    let graph = g("CREATE (a:N), (b:N), (a)-[:R]->(b)");
    let pred = |gg: &Graph| {
        if gg.node_count() > 1 {
            Some("ClassA".to_string())
        } else {
            Some("ClassB".to_string())
        }
    };
    let out = shrink_graph(&graph, "ClassA", &pred);
    assert_eq!(out.node_count(), 2);
}

#[test]
fn simplifies_values() {
    let graph = g("CREATE (a:N {v:42, s:'hello', b:true}), (b:N)");
    let pred = |gg: &Graph| {
        if gg
            .nodes
            .first()
            .is_some_and(|n| n.props.contains_key("v"))
        {
            Some("T".to_string())
        } else {
            None
        }
    };
    let out = shrink_graph(&graph, "T", &pred);
    let n0 = &out.nodes[0];
    assert!(n0.props.contains_key("v"));
    match n0.props.get("v") {
        Some(Value::Int(i)) => assert!(*i <= 1),
        other => panic!("expected small int, got {other:?}"),
    }
}
