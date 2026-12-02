//! gainsay command line interface.
#![forbid(unsafe_code)]

use gainsay_core::{self, CheckConfig, Verdict};
use gainsay_diff::DiffConfig;
use gainsay_exec::{ExecConfig, exec_query};
use gainsay_graph::{Graph, Value, parse_create_script, to_create_script};
use gainsay_parse::parse;
use std::collections::BTreeMap;
use std::process::ExitCode;
use std::time::Instant;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        usage();
        return ExitCode::from(2);
    }
    let cmd = args[0].as_str();
    let rest = &args[1..];
    match cmd {
        "check" => cmd_check(rest),
        "run" => cmd_run(rest),
        "gen" => cmd_gen(rest),
        "batch" => cmd_batch(rest),
        "validate" => {
            eprintln!("gainsay validate: requires the `engines` feature (not built)");
            ExitCode::from(2)
        }
        "--help" | "-h" | "help" => {
            usage();
            ExitCode::SUCCESS
        }
        other => {
            eprintln!("gainsay: unknown command `{other}`");
            usage();
            ExitCode::from(2)
        }
    }
}

fn usage() {
    eprintln!(
        "gainsay - refute Cypher query equivalence with counterexample graphs\n\
         \n\
         USAGE:\n\
         \x20 gainsay check  --ref ref.cypher --cand cand.cypher [opts]\n\
         \x20 gainsay run    --query q.cypher --graph g.cypher\n\
         \x20 gainsay gen    --schema schema.json --seed 1 --nodes 5\n\
         \x20 gainsay batch  pairs.jsonl --out results.jsonl [--jobs N]\n\
         \x20 gainsay validate --engine bolt://localhost:7687\n\
         \n\
         check opts: [--schema f] [--trials N] [--max-nodes N] [--seed N]\n\
         \x20 [--timeout-ms N] [--jobs N] [--format text|json]\n\
         \x20 [--strict-columns] [--float-eps x] [--guided-frac x]\n\
         \n\
         exit codes: 0 no difference found, 1 counterexample,\n\
         \x20 2 unsupported/parse error, 3 inconclusive"
    );
}

// ---------------------------------------------------------------------------
// tiny flag parser: --key value | --flag | positional
// ---------------------------------------------------------------------------

struct Args {
    flags: BTreeMap<String, String>,
    bools: BTreeMap<String, bool>,
    pos: Vec<String>,
}

fn parse_args(rest: &[String]) -> Args {
    let mut a = Args {
        flags: BTreeMap::new(),
        bools: BTreeMap::new(),
        pos: Vec::new(),
    };
    let mut i = 0;
    while i < rest.len() {
        let s = &rest[i];
        if let Some(k) = s.strip_prefix("--") {
            if i + 1 < rest.len() && !rest[i + 1].starts_with("--") {
                a.flags.insert(k.to_string(), rest[i + 1].clone());
                i += 2;
            } else {
                a.bools.insert(k.to_string(), true);
                i += 1;
            }
        } else {
            a.pos.push(s.clone());
            i += 1;
        }
    }
    a
}

impl Args {
    fn get(&self, k: &str) -> Option<&str> {
        self.flags.get(k).map(String::as_str)
    }
    fn has(&self, k: &str) -> bool {
        self.bools.contains_key(k) || self.flags.contains_key(k)
    }
    fn need(&self, k: &str) -> Result<String, String> {
        self.get(k)
            .map(str::to_string)
            .ok_or_else(|| format!("missing required --{k}"))
    }
    fn num<T: std::str::FromStr>(&self, k: &str, default: T) -> Result<T, String> {
        match self.get(k) {
            Some(v) => v.parse::<T>().map_err(|_| format!("bad --{k} value `{v}`")),
            None => Ok(default),
        }
    }
}

fn read_file(path: &str) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| format!("cannot read {path}: {e}"))
}

// ---------------------------------------------------------------------------
// check
// ---------------------------------------------------------------------------

fn cmd_check(rest: &[String]) -> ExitCode {
    let a = parse_args(rest);
    let ref_src = match a.need("ref").and_then(|p| read_file(&p)) {
        Ok(s) => s,
        Err(e) => return fail(&e),
    };
    let cand_src = match a.need("cand").and_then(|p| read_file(&p)) {
        Ok(s) => s,
        Err(e) => return fail(&e),
    };
    let format = a.get("format").unwrap_or("text").to_string();

    let cfg = CheckConfig {
        exec: ExecConfig {
            timeout: std::time::Duration::from_millis(a.num("timeout-ms", 500u64).unwrap_or(500)),
            ..Default::default()
        },
        diff: DiffConfig {
            strict_columns: a.has("strict-columns"),
            float_eps: a.get("float-eps").and_then(|v| v.parse::<f64>().ok()),
        },
        trials: a.num("trials", 20_000u64).unwrap_or(20_000),
        seed: a.num("seed", 42u64).unwrap_or(42),
        max_nodes: a.num("max-nodes", 8usize).unwrap_or(8),
        jobs: a.num("jobs", 0usize).unwrap_or(0),
        guided_fraction: a.num("guided-frac", 0.25f64).unwrap_or(0.25),
    };
    // --schema json overrides/extends inferred schema (applied inside check
    // via env var is ugly; for v1 we merge by pre-seeding is not supported -
    // schema flag reserved, see SUPPORTED.md)
    if a.has("schema") {
        eprintln!("note: --schema is accepted but schema merging lands with the dataset milestone");
    }

    let start = Instant::now();
    let verdict = gainsay_core::check(&ref_src, &cand_src, &cfg);
    let elapsed = start.elapsed().as_millis() as u64;
    let code = verdict.exit_code();

    if format == "json" {
        let j = gainsay_core::to_json(&verdict, &cfg, elapsed);
        println!("{}", serde_json::to_string_pretty(&j).unwrap_or_default());
    } else {
        print_text(&verdict);
    }
    ExitCode::from(code as u8)
}

fn print_text(v: &Verdict) {
    match v {
        Verdict::Counterexample(cex) => {
            let trial_str = if cex.trial == u64::MAX {
                "exhaustive".to_string()
            } else {
                cex.trial.to_string()
            };
            println!(
                "COUNTEREXAMPLE  (class: {}, seed {}, trial {})",
                cex.class.as_str(),
                cex.seed,
                trial_str
            );
            println!();
            println!("Graph (paste into Neo4j / Memgraph):");
            for line in cex.create_script.lines() {
                println!("  {line}");
            }
            println!();
            if let (Some(r), Some(c)) = (&cex.ref_result, &cex.cand_result) {
                println!("Reference result ({} rows):", r.rows.len());
                print_rows(r);
                println!("Candidate result ({} rows):", c.rows.len());
                print_rows(c);
            }
            if let Some(e) = &cex.ref_error {
                println!("Reference error: {e}");
            }
            if let Some(e) = &cex.cand_error {
                println!("Candidate error: {e}");
            }
            println!(
                "Reproduce: gainsay check --ref <ref> --cand <cand> --seed {}",
                cex.seed
            );
        }
        Verdict::NoDifferenceFound {
            graphs_tried,
            coverage,
        } => {
            println!(
                "NO DIFFERENCE FOUND in {graphs_tried} graphs (coverage {:.0}%)",
                coverage * 100.0
            );
            println!("(this is not a proof - only that no counterexample was found)");
        }
        Verdict::Inconclusive {
            reason,
            graphs_tried,
        } => {
            println!("INCONCLUSIVE after {graphs_tried} graphs: {reason}");
        }
        Verdict::Unsupported { which, feature } => {
            println!("UNSUPPORTED ({which}): {feature}");
        }
        Verdict::ParseError { which, error } => {
            println!("PARSE ERROR ({which}): {error}");
        }
    }
}

fn print_rows(rs: &gainsay_exec::ResultSet) {
    print!("  | {} |", rs.columns.join(" | "));
    println!();
    for row in rs.rows.iter().take(10) {
        let cells: Vec<String> = row.iter().map(value_str).collect();
        print!("  | {} |", cells.join(" | "));
        println!();
    }
    if rs.rows.len() > 10 {
        println!("  ... {} more rows", rs.rows.len() - 10);
    }
}

fn value_str(v: &Value) -> String {
    match v {
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Int(i) => i.to_string(),
        Value::Float(f) => format!("{f}"),
        Value::Str(s) => format!("'{s}'"),
        Value::List(xs) => format!(
            "[{}]",
            xs.iter().map(value_str).collect::<Vec<_>>().join(", ")
        ),
        Value::Map(m) => format!(
            "{{{}}}",
            m.iter()
                .map(|(k, v)| format!("{k}: {}", value_str(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Value::Temporal(t) => format!("'{}'", t.display()),
        Value::Point(p) => {
            if p.wgs84 {
                format!("point({{latitude: {}, longitude: {}}})", p.y, p.x)
            } else {
                format!("point({{x: {}, y: {}}})", p.x, p.y)
            }
        }
        Value::Node(id) => format!("node#{id}"),
        Value::Edge(id) => format!("rel#{id}"),
        Value::Path(_) => "path".into(),
    }
}

// ---------------------------------------------------------------------------
// run
// ---------------------------------------------------------------------------

fn cmd_run(rest: &[String]) -> ExitCode {
    let a = parse_args(rest);
    let qsrc = match a.need("query").and_then(|p| read_file(&p)) {
        Ok(s) => s,
        Err(e) => return fail(&e),
    };
    let gsrc = match a.need("graph").and_then(|p| read_file(&p)) {
        Ok(s) => s,
        Err(e) => return fail(&e),
    };
    let q = match parse(&qsrc) {
        Ok(q) => q,
        Err(e) => return fail(&format!("parse error: {e}")),
    };
    let g: Graph = match parse_create_script(&gsrc) {
        Ok(g) => g,
        Err(e) => return fail(&format!("graph parse error: {e}")),
    };
    match exec_query(&q, &g, &ExecConfig::default()) {
        Ok(rs) => {
            print_rows(&rs);
            ExitCode::SUCCESS
        }
        Err(e) => fail(&format!("exec error: {e}")),
    }
}

// ---------------------------------------------------------------------------
// gen
// ---------------------------------------------------------------------------

fn cmd_gen(rest: &[String]) -> ExitCode {
    let a = parse_args(rest);
    let schema_json = match a.need("schema").and_then(|p| read_file(&p)) {
        Ok(s) => s,
        Err(e) => return fail(&e),
    };
    let schema = match gainsay_core::schema_from_json(&schema_json) {
        Ok(s) => s,
        Err(e) => return fail(&e),
    };
    let seed: u64 = a.num("seed", 1).unwrap_or(1);
    let nodes: usize = a.num("nodes", 5).unwrap_or(5);
    let trial: u64 = a.num("trial", 0).unwrap_or(0);
    // generate `nodes`-sized graph deterministically
    let g = gainsay_gen::random_graph(&schema, seed, trial, nodes.max(1));
    match to_create_script(&g) {
        Ok(s) => {
            println!("{s}");
            ExitCode::SUCCESS
        }
        Err(e) => fail(&format!("cannot print graph: {e}")),
    }
}

// ---------------------------------------------------------------------------
// batch
// ---------------------------------------------------------------------------

fn cmd_batch(rest: &[String]) -> ExitCode {
    let a = parse_args(rest);
    let pairs_path = match a.pos.first() {
        Some(p) => p.clone(),
        None => return fail("batch requires pairs.jsonl positional arg"),
    };
    let out_path = match a.need("out") {
        Ok(p) => p,
        Err(e) => return fail(&e),
    };
    let jobs: usize = a.num("jobs", 0).unwrap_or(0);
    let _ = jobs;
    let input = match read_file(&pairs_path) {
        Ok(s) => s,
        Err(e) => return fail(&e),
    };
    let cfg = CheckConfig::default();
    let mut out = String::new();
    let mut n = 0usize;
    for (lineno, line) in input.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let v: serde_json::Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("line {}: bad json: {e}", lineno + 1);
                continue;
            }
        };
        let ref_q = v["ref"].as_str().unwrap_or("");
        let cand_q = v["cand"].as_str().unwrap_or("");
        let verdict = gainsay_core::check(ref_q, cand_q, &cfg);
        let j = gainsay_core::to_json(&verdict, &cfg, 0);
        out.push_str(&serde_json::to_string(&j).unwrap_or_default());
        out.push('\n');
        n += 1;
    }
    if let Err(e) = std::fs::write(&out_path, out) {
        return fail(&format!("cannot write {out_path}: {e}"));
    }
    println!("wrote {n} results to {out_path}");
    ExitCode::SUCCESS
}

fn fail(msg: &str) -> ExitCode {
    eprintln!("gainsay: {msg}");
    ExitCode::from(2)
}
