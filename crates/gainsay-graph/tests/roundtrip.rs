use gainsay_graph::{Edge, Graph, Node, Value, parse_create_script, to_create_script};
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use std::collections::{BTreeMap, BTreeSet};

fn rand_value(rng: &mut StdRng, depth: u32) -> Value {
    let choice = if depth > 2 { 6 } else { 8 };
    match rng.random_range(0..choice) {
        0 => Value::Null,
        1 => Value::Bool(rng.random()),
        2 => Value::Int(rng.random_range(-5..=5)),
        3 => Value::Float(rng.random_range(-5.0..5.0)),
        4 => Value::Str(
            ["a", "b", "x y", "it's", "", "é"]
                .choose(&mut *rng)
                .unwrap()
                .to_string(),
        ),
        5 => Value::List(
            (0..rng.random_range(0..3))
                .map(|_| rand_value(rng, depth + 1))
                .collect(),
        ),
        _ => Value::Int(rng.random_range(0..100)),
    }
}

fn rand_graph(rng: &mut StdRng) -> Graph {
    let n = rng.random_range(0..=6usize);
    let labels = ["A", "B", "C", "Person", "knows"];
    let etypes = ["R", "KNOWS", "LINK"];
    let keys = ["name", "age", "x", "flag"];

    let mut nodes = Vec::new();
    for i in 0..n {
        let mut node = Node::new(i as u32);
        // 0-2 labels
        for _ in 0..rng.random_range(0..=2) {
            node.labels
                .insert(labels.choose(&mut *rng).unwrap().to_string());
        }
        for _ in 0..rng.random_range(0..=3) {
            let v = rand_value(rng, 0);
            // Neo4j cannot store a bare null property value
            if !v.is_null() {
                node.props
                    .insert(keys.choose(&mut *rng).unwrap().to_string(), v);
            }
        }
        nodes.push(node);
    }

    let mut edges = Vec::new();
    if n > 0 {
        let m = rng.random_range(0..=(n * 2).min(12));
        for _ in 0..m {
            let src = rng.random_range(0..n) as u32;
            let dst = rng.random_range(0..n) as u32; // self-loops allowed
            let mut e = Edge::new(
                edges.len() as u32,
                src,
                dst,
                *etypes.choose(&mut *rng).unwrap(),
            );
            for _ in 0..rng.random_range(0..=2) {
                let v = rand_value(rng, 0);
                if !v.is_null() {
                    e.props
                        .insert(keys.choose(&mut *rng).unwrap().to_string(), v);
                }
            }
            edges.push(e);
        }
    }
    Graph::new(nodes, edges).unwrap()
}

use rand::seq::IndexedRandom;

#[test]
fn roundtrip_50_random_graphs() {
    let mut rng = StdRng::seed_from_u64(42);
    for i in 0..50 {
        let g = rand_graph(&mut rng);
        let script = to_create_script(&g).unwrap();
        let back = parse_create_script(&script)
            .unwrap_or_else(|e| panic!("graph {i} failed to parse:\n{script}\n{e}"));
        assert_eq!(
            g,
            back,
            "round-trip mismatch on graph {i}:\n{}",
            to_create_script(&g).unwrap()
        );
    }
}

#[test]
fn empty_graph() {
    let g = Graph::empty();
    assert_eq!(to_create_script(&g).unwrap(), "");
    assert_eq!(parse_create_script("").unwrap(), Graph::empty());
    assert_eq!(parse_create_script("  \n; ;").unwrap(), Graph::empty());
}

#[test]
fn hand_written() {
    let g = parse_create_script(
        "CREATE (a:Person {name:'x', age: 3}), (b:Person {name:'y'}), \
         (a)-[e:KNOWS {since: 2020}]->(b), (b)-[:KNOWS]->(a);",
    )
    .unwrap();
    assert_eq!(g.node_count(), 2);
    assert_eq!(g.edge_count(), 2);
    let script = to_create_script(&g).unwrap();
    let g2 = parse_create_script(&script).unwrap();
    assert_eq!(g, g2);
}

#[test]
fn parallel_edges_and_self_loops() {
    let g =
        parse_create_script("CREATE (a), (a)-[:R]->(a), (a)-[:R]->(a), (a)-[:S]->(a);").unwrap();
    assert_eq!(g.edge_count(), 3);
    assert_eq!(g.out_edges(0).len(), 3);
    // all three edges are self-loops on node 0
    for e in &g.edges {
        assert_eq!((e.src, e.dst), (0, 0));
    }
}

#[test]
fn incoming_direction() {
    let g = parse_create_script("CREATE (a), (b), (a)<-[r:R]-(b);").unwrap();
    assert_eq!(g.edges[0].src, 1); // b -> a
    assert_eq!(g.edges[0].dst, 0);
}

#[test]
fn bad_input_errors_not_panics() {
    for bad in [
        "CREATE (a",
        "CREATE [x]",
        "hello",
        "CREATE (a)-[e:]->(b)",
        "CREATE (a)-[]",
        "CREATE ((a))",
        "CREATE (a {k:})",
    ] {
        assert!(parse_create_script(bad).is_err(), "should fail: {bad}");
    }
}

#[test]
fn prop_values_roundtrip() {
    let mut props = BTreeMap::new();
    props.insert("n".to_string(), Value::Int(-42));
    props.insert("f".to_string(), Value::Float(1.5));
    props.insert("f2".to_string(), Value::Float(2.0));
    props.insert("s".to_string(), Value::Str("it's".into()));
    props.insert("b".to_string(), Value::Bool(true));
    // Neo4j cannot store a bare null property; null is still legal inside
    // lists, so exercise it there instead.
    props.insert(
        "l".to_string(),
        Value::List(vec![Value::Int(1), Value::Str("x".into()), Value::Null]),
    );
    let mut n = Node::new(0);
    n.props = props;
    let mut labels = BTreeSet::new();
    labels.insert("L".to_string());
    n.labels = labels;
    let g = Graph::new(vec![n], vec![]).unwrap();
    let back = parse_create_script(&to_create_script(&g).unwrap()).unwrap();
    assert_eq!(g, back);
}
