# Gainsay

gainsay (verb): to deny or contradict. This tool contradicts graph queries:
given two Cypher queries that are *supposed* to mean the same thing, it hunts
for a tiny graph where they disagree and shows you that graph.

LLM-generated Cypher often runs without error but returns the wrong rows.
Gainsay does property-based differential testing: it generates small random
property graphs, runs both queries, and when results differ, shrinks to the
smallest graph that still differs. Every "not the same" verdict comes with a
concrete, replayable witness graph.

**What it does NOT do:** it never proves equivalence. A clean run means "no
difference found in N graphs", nothing more. `check` is read-only (queries
run on private graph copies); the executor itself supports `CREATE`,
`MERGE`, `SET`, `DELETE`/`DETACH DELETE` via `exec_query_mut`/`exec_script`.
Offline, deterministic per seed, and validated against the openCypher TCK:
**2430/2430 scenarios pass, 0 fail, 0 skip** (160 feature files).

See `GAINSAY_PROJECT_SPEC.md` for the full specification,
`SUPPORTED.md` for the exact supported query subset, and
`tests/tck/REPORT.md` for the conformance report.

## Install

```sh
cargo install gainsay-cli   # prebuilt binary, v0.2.1+
```

Or from source:

```sh
git clone https://github.com/Biggest-Bee/Gainsay
cd Gainsay && cargo build --release -p gainsay-cli
```

Requires Rust 1.85+ (edition 2024).

## Agent skill

`skills/gainsay/SKILL.md` teaches coding agents (Devin, Claude Code, Codex,
etc.) to run equivalence checks, execute queries, and generate graphs
through the CLI. Install it with your agent's skills mechanism or copy the
folder into your project's skills directory.

## Crates

All published on crates.io at `0.2.1`:

| Crate | Role |
|---|---|
| `gainsay-cli` | `gainsay` binary: `check`, `run`, `gen`, `batch`, `validate` |
| `gainsay-core` | Orchestration: search loop, schema inference, verdicts |
| `gainsay-graph` | Property-graph model, `CREATE`-script parser/printer, temporal types |
| `gainsay-parse` | Cypher lexer/parser (openCypher subset) |
| `gainsay-exec` | Query executor: matching, 3VL, aggregation, write clauses |
| `gainsay-gen` | Random/exhaustive graph + schema generation |
| `gainsay-diff` | Result-set comparison and mismatch classification |
| `gainsay-shrink` | Delta-debugging graph/query shrinker |

`gainsay-engines` (live Bolt adapter) is in the workspace but not yet
published.

## Demos

### 1. A flipped edge direction

`ref.cypher`: `MATCH (n:N)-[:R]->(m:N) RETURN n, m`
`cand.cypher`: `MATCH (n:N)<-[:R]-(m:N) RETURN n, m`

```
$ gainsay check --ref ref.cypher --cand cand.cypher
COUNTEREXAMPLE  (class: MissingRows, seed 42, trial exhaustive)

Graph (paste into Neo4j / Memgraph):
  CREATE (n0:N), (n1:N), (n0)-[e0:R]->(n1);

Reference result (1 rows):        Candidate result (1 rows):
  | n | m |                         | n | m |
  | node#0 | node#1 |               | node#1 | node#0 |
```

### 2. A missing `{v:1}` property filter

`ref.cypher`: `MATCH (n:N {v:1}) RETURN n`
`cand.cypher`: `MATCH (n:N) RETURN n`

```
$ gainsay check --ref ref.cypher --cand cand.cypher --seed 3
COUNTEREXAMPLE  (class: ExtraRows, seed 3, trial exhaustive)

Graph (paste into Neo4j / Memgraph):
  CREATE (n0:N);

Reference result (0 rows):        Candidate result (1 rows):
  | n |                             | n |
  | (empty)                         | node#0 |
```

### 3. JSON output for pipelines

```
$ gainsay check --ref ref.cypher --cand cand.cypher --format json
{
  "schema_version": 1,
  "verdict": "counterexample",
  "class": "ExtraRows",
  "create_script": "CREATE (n0:N);\n",
  ...
}
```

## Commands

```
gainsay check  --ref ref.cypher --cand cand.cypher [--trials N] [--seed N]
               [--max-nodes N] [--timeout-ms N] [--jobs N] [--format json]
               [--strict-columns] [--float-eps x] [--guided-frac x]
gainsay run    --query q.cypher --graph g.cypher     # execute one query
               # (write clauses run on a private copy; graph file unchanged)
gainsay gen    --schema schema.json --seed 1 --nodes 5 --trial 0
gainsay batch  pairs.jsonl --out results.jsonl       # dataset labeling
gainsay validate --engine bolt://localhost:7687      # live-engine adapter (WIP)
```

Exit codes: `0` no difference found - `1` counterexample -
`2` unsupported/parse error - `3` inconclusive.

## How it works

1. **Parse** both queries into a shared AST (unsupported features are
   rejected with `Unsupported(<feature>)`, never approximated).
2. **Infer a schema** from both queries: labels, relationship types,
   property names and types, plus decoy labels/types so wrong queries that
   ignore them still differ.
3. **Generate graphs**: exhaustive small graphs first, then seeded random
   graphs (self-loops, parallel edges, absent properties, multi-label nodes)
   plus query-guided graphs that instantiate the reference pattern.
4. **Execute** both queries on each graph with correct openCypher semantics
   (three-valued logic, bag semantics, relationship uniqueness per `MATCH`,
   implicit-grouping aggregation).
5. **On a difference**: shrink the witness graph by delta-debugging while
   preserving the same mismatch class, classify it (`MissingRows`,
   `ExtraRows`, `TypeDiff`, `ErrorDiff`, ...), and print a replayable
   `CREATE` script.

## What it does NOT do

- **No proofs.** "No difference found" is a bounded search result, not
  equivalence. Coverage stats tell you how weak the result is.
- **No `CALL`/procedures, `LOAD CSV`, regex `=~`, or temporal literals**
  (`date'2024-01-01'` - the `date({...})` function forms work). See
  `SUPPORTED.md` for the exact subset.
- **No GQL, Gremlin, or performance work.** Graphs are tiny (<= ~10 nodes).
- **`id()`-dependent results are engine-specific** - comparisons happen on
  Gainsay's own graphs only.

## Status

v0.2.1 (tag `v2026-12-01.1`). M0-M7 implemented: parser, executor (incl.
write clauses and temporal types), generators, diff/search loop, shrinker,
CLI. The vendored openCypher TCK subset passes 2430/2430 with zero skips.
Remaining work: the real-engine Bolt adapter (`gainsay-engines`) and the
full upstream TCK corpus.
