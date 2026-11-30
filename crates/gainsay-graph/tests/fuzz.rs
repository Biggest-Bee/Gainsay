//! Mutation fuzz: parser must never panic, only Ok/Err.
use gainsay_graph::parse_create_script;
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};

const SEEDS: &[&str] = &[
    "CREATE (a:Person {name:'x', age:3}), (b)-[e:KNOWS {since:2020}]->(a);",
    "CREATE (a), (a)-[:R]->(a), (b)<-[r:S|T]-(c {k:[1,2.5,'s',null,true]}), (`w v`:`l l`);",
    "CREATE\n  (a:A:B {x: -5, y: 1.5e3, z: 'it\\'s'}),\n  // comment\n  (a)-[:R {p:{}}]->();",
];

#[test]
fn mutations_never_panic() {
    let mut rng = StdRng::seed_from_u64(7);
    for seed in SEEDS {
        let bytes = seed.as_bytes();
        for _ in 0..3000 {
            let mut v: Vec<u8> = bytes.to_vec();
            // 1-3 random mutations
            for _ in 0..rng.random_range(1..=3) {
                if v.is_empty() {
                    break;
                }
                match rng.random_range(0..3) {
                    0 => {
                        // delete a byte
                        let i = rng.random_range(0..v.len());
                        v.remove(i);
                    }
                    1 => {
                        // insert a random ascii byte
                        let i = rng.random_range(0..=v.len());
                        let c = rng.random_range(32u8..127);
                        v.insert(i, c);
                    }
                    _ => {
                        // replace a byte
                        let i = rng.random_range(0..v.len());
                        v[i] = rng.random_range(32u8..127);
                    }
                }
            }
            // Must be valid UTF-8 for &str; skip otherwise (String::from_utf8_lossy
            // would change semantics - we want raw behavior).
            if let Ok(s) = String::from_utf8(v) {
                let _ = parse_create_script(&s); // must not panic
            }
        }
    }
}

#[test]
fn deep_nesting_is_error_not_crash() {
    let deep = format!("CREATE (a {{k: {}}});", "[".repeat(500) + &"]".repeat(500));
    let r = parse_create_script(&deep);
    assert!(r.is_err(), "deep nesting should error, got {r:?}");

    // just under the limit parses fine
    let ok_depth = 50;
    let shallow = format!(
        "CREATE (a {{k: {}}});",
        "[".repeat(ok_depth) + &"]".repeat(ok_depth)
    );
    assert!(parse_create_script(&shallow).is_ok());
}

#[test]
fn garbage_never_panics() {
    for s in [
        "\u{0}\u{0}\u{0}",
        "CREATE (",
        "CREATE ".repeat(100).as_str(),
        "🎉🎉🎉",
        "CREATE (a {k: '",
        "\u{fffd}",
    ] {
        let _ = parse_create_script(s);
    }
}
