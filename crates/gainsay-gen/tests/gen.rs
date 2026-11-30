//! Generator tests: reproducibility, edge-case coverage, schema inference.
use gainsay_gen::*;
use gainsay_graph::{Value, parse_create_script, to_create_script};
use gainsay_parse::parse;

fn schema_for(queries: &[&str]) -> Schema {
    let asts: Vec<_> = queries.iter().map(|q| parse(q).unwrap()).collect();
    infer_schema(&asts[0], asts.get(1).unwrap_or(&asts[0]))
}

#[test]
fn schema_inference_collects_names() {
    let s = schema_for(&[
        "MATCH (n:Person)-[r:KNOWS]->(m:Person) WHERE n.age > 30 RETURN n.name, r.since",
        "MATCH (n:Person) RETURN n.name",
    ]);
    assert!(s.labels.contains("Person"));
    assert!(s.rel_types.contains("KNOWS"));
    assert!(s.node_props.contains_key("age"));
    assert!(s.node_props.contains_key("name"));
    assert!(s.edge_props.contains_key("since"));
    assert_eq!(s.node_props["age"].kind, PropKind::Int);
    // `n.name` is never compared to a literal -> honestly inferred as Any
    assert_eq!(s.node_props["name"].kind, PropKind::Any);
    // decoys always present
    assert!(!s.labels.contains(&s.decoy_label) || s.decoy_label.starts_with("__"));
}

#[test]
fn random_graph_reproducible() {
    let s = schema_for(&["MATCH (n:N {v:1}) RETURN n"]);
    let g1 = random_graph(&s, 42, 7, 6);
    let g2 = random_graph(&s, 42, 7, 6);
    assert_eq!(g1, g2);
    let g3 = random_graph(&s, 42, 8, 6);
    assert_ne!(g1, g3); // different trial -> (almost surely) different graph
}

#[test]
fn random_graph_covers_edge_cases() {
    let s = schema_for(&["MATCH (a:N {v:1})-[r:R {w:2}]->(b:N) RETURN a"]);
    let mut saw_self_loop = false;
    let mut saw_parallel = false;
    let mut saw_absent_prop = false;
    for t in 0..300u64 {
        let g = random_graph(&s, 1, t, 5);
        for e in &g.edges {
            if e.src == e.dst {
                saw_self_loop = true;
            }
        }
        // parallel edges: same (src,dst,ty) appearing twice
        for i in 0..g.edges.len() {
            for j in i + 1..g.edges.len() {
                let (a, b) = (&g.edges[i], &g.edges[j]);
                if a.src == b.src && a.dst == b.dst && a.ty == b.ty {
                    saw_parallel = true;
                }
            }
        }
        // absent prop: some node lacks a schema prop
        for n in &g.nodes {
            if s.node_props.keys().any(|k| !n.props.contains_key(k)) {
                saw_absent_prop = true;
            }
        }
        if saw_self_loop && saw_parallel && saw_absent_prop {
            break;
        }
    }
    assert!(saw_self_loop, "no self-loop generated in 300 trials");
    assert!(saw_parallel, "no parallel edges in 300 trials");
    assert!(saw_absent_prop, "no absent props in 300 trials");
}

#[test]
fn exhaustive_produces_small_graphs() {
    let s = schema_for(&["MATCH (n:N {v:1}) RETURN n"]);
    let gs = exhaustive_graphs(&s, 3, 100);
    assert!(!gs.is_empty());
    assert!(gs.iter().all(|g| g.node_count() <= 3));
    // includes the empty graph
    assert!(gs.iter().any(|g| g.node_count() == 0));
}

#[test]
fn query_guided_instantiates_pattern() {
    let q = parse("MATCH (a:P {name:'x'})-[r:KNOWS]->(b:P) RETURN a, b").unwrap();
    let s = schema_for(&["MATCH (a:P)-[:KNOWS]->(b:P) RETURN a"]);
    let mut rng = rng_for(9, 0);
    let g = query_guided_graph(&q, &s, 9, 0);
    let _ = &mut rng;
    // should contain at least the pattern's nodes/edge
    assert!(g.node_count() >= 2);
    assert!(g.edge_count() >= 1);
    // the KNOWS edge connects the two P nodes in some direction
    assert!(g.edges.iter().any(|e| e.ty == "KNOWS"));
}

#[test]
fn generated_graphs_roundtrip_create_script() {
    let s = schema_for(&["MATCH (n:N {v:1, name:'a'}) RETURN n"]);
    for t in 0..20u64 {
        let g = random_graph(&s, 5, t, 5);
        let script = to_create_script(&g).expect("print");
        let g2 = parse_create_script(&script).expect("reparse");
        assert_eq!(g, g2);
    }
}

#[test]
fn value_pools_have_collisions() {
    // pools stay tiny so equal values collide (DISTINCT/count bugs surface)
    let s = schema_for(&["MATCH (n:N) WHERE n.v = 1 RETURN n"]);
    let ps = &s.node_props["v"];
    assert!(ps.pool.len() <= 4);
    assert!(ps.pool.contains(&Value::Int(1)));
    assert!(ps.pool.contains(&Value::Int(0)) || ps.pool.contains(&Value::Int(2)));
}
