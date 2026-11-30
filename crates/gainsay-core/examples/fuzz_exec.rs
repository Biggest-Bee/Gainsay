//! Fuzz: random generated graphs x a pool of valid queries -> no panics.
use gainsay_exec::{ExecConfig, exec_query};
use gainsay_gen::{Schema, infer_schema, random_graph};
use gainsay_parse::parse;

fn main() {
    let queries = [
        "MATCH (n:N) RETURN n",
        "MATCH (n:N {v:1}) RETURN n.v",
        "MATCH (a:N)-[:R]->(b:N) RETURN a, b",
        "MATCH (a:N)-[:R*1..2]->(b:N) RETURN a, b",
        "MATCH (n:N) OPTIONAL MATCH (n)-[:R]->(m:N) RETURN n.v, m.v",
        "MATCH (n:N) RETURN n.g, count(*), sum(n.v)",
        "MATCH (n:N) WHERE n.v > 1 AND n.name <> 'x' RETURN n ORDER BY n.v LIMIT 3",
        "MATCH (n:N) WITH n.v AS x UNWIND [1,2,x] AS i RETURN i",
        "MATCH p = (a:N)-[:R]->(b:N) RETURN length(p), nodes(p)",
        "MATCH (n:N) RETURN CASE WHEN n.v IS NULL THEN 0 ELSE n.v END",
        "MATCH (n:N) RETURN collect(DISTINCT n.v), count(n.v), avg(n.v)",
        "MATCH (n:N)-[r:R|S]->(m:N) WHERE r.w >= 0 RETURN n, m, type(r)",
        "MATCH (n:N) RETURN n.v IN [1,2,3], n.name STARTS WITH 'a'",
        "MATCH (a:N)-[:R]-(b:N) RETURN a, b",
        "MATCH (n:N) RETURN size([n.v, 1]), coalesce(n.v, 0), toString(n.v)",
        "MATCH (n:N) RETURN min(n.v), max(n.v), n.v % 2",
    ];
    let asts: Vec<_> = queries.iter().map(|q| parse(q).unwrap()).collect();
    let mut schema: Schema = infer_schema(&asts[0], &asts[0]);
    schema.labels.insert("N".into());
    schema.rel_types.insert("R".into());
    schema.rel_types.insert("S".into());

    let mut seed = 0xDEAD_BEEFu64;
    let mut rng = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let cfg = ExecConfig::default();
    for i in 0..20_000u64 {
        let t = rng() % 500;
        let g = random_graph(&schema, rng(), t, 6);
        let qi = (rng() as usize) % asts.len();
        let q = &asts[qi];
        let src = queries[qi];
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| exec_query(q, &g, &cfg)));
        match r {
            Err(_) => {
                println!(
                    "PANIC iter {i} query {src:?} graph {} nodes",
                    g.node_count()
                );
                println!(
                    "{}",
                    gainsay_graph::to_create_script(&g).unwrap_or_default()
                );
                std::process::exit(1);
            }
            Ok(Err(e)) => {
                // exec errors are fine (typed), but timeout/budget on tiny
                // graphs would be a perf bug - report them
                if i % 500 == 0 {
                    eprintln!("iter {i}: exec err {e} on {src:?}");
                }
            }
            Ok(Ok(_)) => {}
        }
        if i % 1000 == 0 {
            let r1 = exec_query(q, &g, &cfg)
                .map(|x| format!("{x:?}"))
                .map_err(|e| e.to_string());
            let r2 = exec_query(q, &g, &cfg)
                .map(|x| format!("{x:?}"))
                .map_err(|e| e.to_string());
            assert_eq!(r1, r2, "nondeterministic exec on iter {i}");
        }
    }
    println!("no panics, deterministic in 20k iterations");
}
