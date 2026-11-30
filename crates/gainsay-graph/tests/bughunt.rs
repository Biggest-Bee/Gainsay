// Regression tests for bugs found in review: escape handling in list
// literals, backtick identifiers, NaN serialization, dangling node refs.
use gainsay_graph::{Graph, Node, Value, parse_create_script, to_create_script};
use std::collections::BTreeMap;

#[test]
fn bug1_list_with_escaped_quote() {
    let v = Value::parse_literal("['it\\'s, ok', 2]");
    match v {
        Ok(Value::List(items)) => assert_eq!(items.len(), 2, "got {items:?}"),
        other => panic!("parse failed or wrong: {other:?}"),
    }
}

#[test]
fn bug2_label_with_space_roundtrip() {
    let mut n = Node::new(0);
    n.labels.insert("foo bar".to_string());
    let mut props = BTreeMap::new();
    props.insert("k ey".to_string(), Value::Int(1));
    n.props = props;
    let g = Graph::new(vec![n], vec![]).unwrap();
    let script = to_create_script(&g).unwrap();
    let back = parse_create_script(&script).unwrap();
    assert_eq!(g, back, "script: {script}");
}

#[test]
fn bug3_nan_prop_errors_not_null() {
    let mut n = Node::new(0);
    n.props.insert("x".to_string(), Value::Float(f64::NAN));
    let g = Graph::new(vec![n], vec![]).unwrap();
    assert!(to_create_script(&g).is_err(), "NaN must not become null");
}

#[test]
fn bug4_remove_node_dangling_ref() {
    let mut props = BTreeMap::new();
    props.insert("ref".to_string(), Value::Node(1));
    let mut n0 = Node::new(0);
    n0.props = props;
    let n1 = Node::new(1);
    let g = Graph::new(vec![n0, n1], vec![]).unwrap();
    let g2 = g.remove_node(1).unwrap();
    assert_eq!(g2.nodes[0].props["ref"], Value::Null);
}

#[test]
fn backtick_ident() {
    let g = parse_create_script("CREATE (`my var`:`odd label` {`k ey`: 1});").unwrap();
    assert_eq!(g.node_count(), 1);
    let n = &g.nodes[0];
    assert!(n.labels.contains("odd label"));
    assert_eq!(n.props["k ey"], Value::Int(1));
    // and it round-trips
    let back = parse_create_script(&to_create_script(&g).unwrap()).unwrap();
    assert_eq!(g, back);
}
