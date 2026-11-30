# GAINSAY: Project Specification

> **gainsay** (verb): to deny or contradict. This tool contradicts graph queries: given two Cypher queries that are *supposed* to mean the same thing, it hunts for a tiny graph where they disagree and shows you that graph.

Before publishing, verify the name is free: run `cargo search gainsay` and check `https://crates.io/crates/gainsay` and GitHub. Fallbacks: `gainsay-cli`, `cypher-gainsay`, `gainsay-graph`.

This document is written to be handed to an AI coding agent (and read by a human). Follow the milestones in order. Do not skip the validation steps.

---

## 1. What this is, and why it exists

**Problem.** LLMs generate graph queries (text-to-Cypher). Many of those queries run without error but return the wrong rows. Existing checks mostly ask "did it run?" or "is the result non-empty?". Nobody gives you a fast, local, engine-independent way to ask "is this query actually equivalent to the reference?"

**Prior art to read before building (do not skip):**
- *Proving Cypher Query Equivalence* (ICDE 2025, tool: GraphQE). Formal prover, Java, evaluated on 148 pairs. It tries to *prove* equivalence.
- *Graphiti* (graph vs relational query equivalence, Dillig et al.).
- *VeriEQL*, *QED*, *SQLSolver*, and Microsoft's *QO-Verify* for the SQL side.
- *CypherGuard* (text-to-Cypher correction). It lists semantic result validation as remaining work.

**Gainsay's angle.** It *refutes* instead of proving. It does property-based differential testing: generate small random property graphs, run both queries, and when results differ, shrink to the smallest graph that still differs. Properties:
- Fast and offline. No SMT solver, no cloud, no LLM calls.
- Every "not equivalent" verdict comes with a concrete, replayable witness graph.
- "Equivalent" is never claimed. Only "no difference found in N graphs".

**Positioning caveat.** I could not confirm nothing similar exists (private or unpublished work won't show in search). Before announcing, search GitHub for `cypher differential testing`, `cypher equivalence`, `text2cypher validation`.

## 2. Goals and non-goals

**Goals (v1)**
1. Parse and execute a well-defined read-only openCypher subset on an in-memory property graph, with *correct* semantics.
2. Generate schema-aware random graphs.
3. Find and minimize counterexamples between two queries.
4. Classify why they differ.
5. CLI + JSON output + library API.
6. Validate the executor against the openCypher TCK and a real engine.
7. Ship a dataset of query pairs labeled by the tool.

**Non-goals (v1)**
- Proving equivalence. Writes (`CREATE`, `MERGE`, `SET`, `DELETE`). Procedures (`CALL`). GQL. Gremlin. Performance on large graphs. A GUI.
- If the parser sees an unsupported feature it must return `Unsupported(<feature>)`. Never silently approximate.

## 3. Cypher semantics that matter (the bugs we want to catch)

The executor MUST implement these exactly. Verify each against the openCypher TCK scenarios before trusting it.

1. **Relationship uniqueness within one `MATCH`.** A relationship cannot be bound twice inside a single `MATCH` clause's pattern. Separate `MATCH` clauses may reuse relationships. Nodes may repeat.
2. **Bag semantics.** Results are multisets. Duplicates matter. `DISTINCT` changes results.
3. **Three-valued logic.** Comparisons with `NULL` yield `NULL`. `WHERE` keeps only rows where the predicate is `true`. `AND`/`OR`/`NOT`/`XOR` follow Kleene logic.
4. **Missing property = `NULL`.**
5. **Aggregation.** Implicit grouping: non-aggregate `RETURN`/`WITH` items are the grouping keys. `count(*)` counts rows; `count(x)` skips nulls; `collect` skips nulls; `sum` of nothing and `min`/`max` of nothing behave per TCK.
6. **`OPTIONAL MATCH`** produces nulls on no match; it does not filter.
7. **Direction.** `(a)-[:R]->(b)`, `(a)<-[:R]-(b)`, `(a)-[:R]-(b)` are all different. Check the TCK for how an undirected pattern treats self-loops and parallel edges; do not guess.
8. **Variable-length paths** `*m..n`: relationship uniqueness along the path; `*` unbounded must be capped in our engine (config, default 6) and the cap must be reported if hit.
9. **Ordering.** Row order is undefined without `ORDER BY`. With `ORDER BY`, null ordering and mixed-type ordering follow the Cypher ordering rules (check TCK).
10. **Numbers.** Integer vs float distinction matters (`1` vs `1.0`). Integer division truncates. Overflow must be defined (error).
11. **Strings.** `STARTS WITH`, `ENDS WITH`, `CONTAINS` are case-sensitive.
12. **Labels.** A node can have multiple labels. `(n:A:B)` requires both.

## 4. Architecture

Cargo workspace, current stable Rust, `#![forbid(unsafe_code)]` in every crate.

```
gainsay/
  Cargo.toml                 (workspace)
  crates/
    gainsay-graph/           property graph model + CREATE-script printer/parser
    gainsay-parse/           lexer, parser, AST for the Cypher subset
    gainsay-exec/            executor (semantics live here)
    gainsay-gen/             schema inference + random/exhaustive graph generation
    gainsay-shrink/          minimizer
    gainsay-diff/            result comparison + mismatch classification
    gainsay-core/            search loop, config, orchestration, public API
    gainsay-cli/             binary `gainsay`
    gainsay-engines/         OPTIONAL adapters (Neo4j/Memgraph over Bolt) behind a cargo feature
  tests/
    tck/                     vendored openCypher TCK .feature files (subset) + runner
    corpus/                  query pairs with expected verdicts
  docs/
  GAINSAY_PROJECT_SPEC.md
```

Dependency direction: `cli → core → {gen, shrink, diff, exec} → parse → graph`. No cycles.

### 4.1 Core types (sketch, adapt as needed)

```rust
pub type NodeId = u32;
pub type EdgeId = u32;

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),          // NaN handling: define a total order for canonicalization
    Str(String),
    List(Vec<Value>),
    Node(NodeId),
    Edge(EdgeId),
    Path(Vec<PathStep>),
}

pub struct Node { pub id: NodeId, pub labels: BTreeSet<String>, pub props: BTreeMap<String, Value> }
pub struct Edge { pub id: EdgeId, pub src: NodeId, pub dst: NodeId, pub ty: String, pub props: BTreeMap<String, Value> }

pub struct Graph {
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
    out_adj: Vec<Vec<EdgeId>>,   // built on freeze
    in_adj: Vec<Vec<EdgeId>>,
}

pub struct ResultSet { pub columns: Vec<String>, pub rows: Vec<Vec<Value>>, pub ordered: bool }
```

Use `BTreeMap`/`BTreeSet` everywhere for deterministic iteration. Intern strings only if profiling demands it.

### 4.2 Supported syntax (v1 grammar subset)

```
query        := clause+ RETURN-clause
clause       := MATCH | OPTIONAL MATCH | WITH | UNWIND
MATCH        := [OPTIONAL] MATCH pattern (',' pattern)* [WHERE expr]
pattern      := node (rel node)*
node         := '(' [var] (':' Label)* [props] ')'
rel          := '-' '[' [var] [':' Type ('|' Type)*] [range] [props] ']' '->' | '<-' ... '-' | '-' ... '-'
range        := '*' [int] ['..' [int]]
WITH         := WITH [DISTINCT] items [ORDER BY ...] [SKIP n] [LIMIT n] [WHERE expr]
RETURN       := RETURN [DISTINCT] items [ORDER BY ...] [SKIP n] [LIMIT n]
expr         := literals, variables, property access, comparisons, AND/OR/NOT/XOR,
                IS [NOT] NULL, IN, STARTS WITH/ENDS WITH/CONTAINS, + - * / %,
                CASE, list literals, function calls (see below)
functions    := count, sum, avg, min, max, collect, size, coalesce, toInteger,
                toFloat, toString, id, labels, type, length, nodes, relationships
```

Anything else → `Unsupported`. Keep a living `SUPPORTED.md` listing exactly what works.

**Parser guidance.** Hand-write a recursive-descent/Pratt parser, or use `winnow` or `chumsky`. Do not use ANTLR. Every AST node carries a source span so errors point at the query text. Printing the AST back to Cypher (pretty-printer) is required for round-trip tests.

## 5. Executor design (`gainsay-exec`)

Correctness over speed. Graphs are tiny (≤ ~10 nodes).

1. **Plan-free interpretation.** Walk clauses sequentially, carrying a *table* of bindings (`Vec<Binding>`), like Cypher's conceptual model.
2. **MATCH.** For each incoming binding, enumerate pattern matches by backtracking: pick the first node pattern (candidate nodes filtered by labels/props), expand relationships along the pattern, track a *used-edge set per MATCH clause* for uniqueness, then apply `WHERE`.
3. **OPTIONAL MATCH.** If a binding yields zero matches, emit it once with the new variables bound to `Null`.
4. **WITH/RETURN.** Evaluate projection items; if any contains an aggregate, group by the non-aggregate items; then `DISTINCT`, `ORDER BY`, `SKIP`, `LIMIT` in that order.
5. **Expression evaluation** returns `Result<Value, EvalError>`. Errors (type errors, overflow, division by zero) are *results*, not panics. A query that errors on a graph where the other doesn't is a real finding (`ErrorDiff`).
6. **Resource limits.** Per-query step budget and wall-clock timeout (config). Exceeding it yields `Timeout`, never a hang.

### Executor validation (mandatory, milestone M3)
- Vendor a subset of the **openCypher TCK** (`.feature` files). Write a small Gherkin runner (or use a Gherkin crate) that loads the scenario's graph, runs the query, and compares results. Track pass/skip counts per feature file in `tests/tck/REPORT.md`.
- Skip scenarios that use unsupported features, but *list the skip reason*.
- Optional extra check: with the `engines` feature, run a generated corpus on a real engine (Neo4j or Memgraph via Docker) and require row-for-row agreement with your executor. Any disagreement is a bug in *your* executor until proven otherwise.

**Rule:** if the executor is wrong, every counterexample is untrustworthy. This milestone gates everything else.

## 6. Generator (`gainsay-gen`)

### 6.1 Schema inference
From both ASTs collect:
- node labels, relationship types,
- property names with an inferred type (from literals and operators: `n.age > 3` → numeric; `n.name = 'x'` → string; unknown → "any").
Optionally accept a `schema.json` that overrides/extends this. Always add one or two **decoy** labels/types/properties not mentioned in the queries, because wrong queries often ignore them.

### 6.2 Value pools
For each property keep a *tiny* pool so collisions happen:
- literals from the queries,
- boundary neighbors (`n-1`, `n`, `n+1`),
- `0`, empty string, `Null` (property absent), duplicates.
Pool size 3-4. Collisions and ties are where `DISTINCT`, `count`, and ordering bugs show up.

### 6.3 Graph shapes
Randomize: node count `0..=max_nodes`; labels (including multi-label and no-label nodes); edge density; **self-loops, parallel edges, antiparallel edges, cycles**; edges of types not in the queries; properties present/absent per node.

### 6.4 Modes
1. **Exhaustive-small.** All graphs up to 3 nodes over inferred label/type sets (cap by budget; order by increasing size).
2. **Random.** Seeded RNG (`rand` with `ChaCha`), sizes growing with trial index.
3. **Query-guided.** Occasionally build a graph by *instantiating the reference query's pattern* (so the reference returns something), then perturb it. Queries on random graphs often return empty on both sides, which tells you nothing.

All modes must be reproducible from `(seed, trial_index)`.

## 7. Search loop (`gainsay-core`)

```
fn check(ref_q, cand_q, cfg) -> Verdict
  parse both (error → Verdict::Unsupported / ParseError)
  schema = infer(ref_q, cand_q) ∪ cfg.schema
  for graph in exhaustive_small(schema, cfg):   check pair
  for trial in 0..cfg.trials (parallel with rayon, chunked):
      g = random_graph(schema, cfg.seed, trial)
      r1 = exec(ref_q, g); r2 = exec(cand_q, g)
      if differs(r1, r2): found
  on first found: shrink, classify, return Verdict::Counterexample
  else: Verdict::NoDifferenceFound { graphs_tried, coverage }
```

**Coverage (honest reporting).** Track which clauses/patterns/predicates each query "exercised" (a clause with ≥1 non-empty intermediate table counts). Report e.g. `87% of clauses produced rows`. Low coverage means the "no difference" result is weak. Say so in the output.

**Verdicts:** `Counterexample`, `NoDifferenceFound`, `Inconclusive` (timeouts, ambiguous comparisons), `Unsupported`, `ParseError`.

## 8. Comparison and classification (`gainsay-diff`)

### 8.1 Comparison rules
- Columns compared **by position**. Names are ignored by default (`--strict-columns` to enforce). Different column count → `ColumnCountDiff`.
- Canonicalize rows with a total order over `Value` (Null first, NaN consistent) and compare as **bags** unless ordering matters.
- **Ordering:** if both queries end with `ORDER BY`, compare as a sequence *but only on the sort keys*: rows tied on all sort keys are compared as a bag. If `LIMIT`/`SKIP` is combined with ties at the cut boundary, the result is *nondeterministic*. Return `Inconclusive(Ambiguous)` instead of a false mismatch.
- Floats: exact by default; `--float-eps` optional.
- Int vs float (`1` vs `1.0`) is a `TypeDiff`.

### 8.2 Mismatch classes
`MissingRows`, `ExtraRows`, `MultiplicityDiff`, `OrderDiff`, `ColumnCountDiff`, `ColumnNameDiff`, `TypeDiff`, `NullDiff`, `ErrorDiff`, `TimeoutDiff`.

### 8.3 Heuristic hints (stretch goal, high value for the dataset)
After a mismatch, try cheap mutations of the candidate and see if one removes the difference:
- flip an edge direction → `DirectionSuspect`
- add/remove `DISTINCT` → `DistinctSuspect`
- change `OPTIONAL MATCH` ↔ `MATCH` → `OptionalSuspect`
- drop a label filter → `LabelSuspect`
Hints are *suggestions*, labeled as such.

## 9. Shrinker (`gainsay-shrink`)

Goal: the smallest graph on which the two queries still disagree.

Passes, repeated until a full round makes no progress:
1. Delta-debugging chunk removal of **edges** (halves, quarters, ...).
2. Remove each **node** (and its incident edges).
3. Remove each **property**.
4. Remove each **label** from nodes.
5. **Simplify values:** ints toward `0`/`1`, strings toward `"a"`, lists toward shorter.
6. Optional: merge two nodes with identical labels/props.

A candidate graph is accepted only if the mismatch **still occurs and keeps the same class** (default; `--shrink-any` relaxes this). This prevents sliding into a different, less interesting bug. Shrinking must be deterministic.

## 10. CLI (`gainsay-cli`)

```
gainsay check  --ref ref.cypher --cand cand.cypher
               [--schema schema.json] [--trials 20000] [--max-nodes 8]
               [--seed 42] [--timeout-ms 200] [--jobs N]
               [--format text|json] [--strict-columns] [--float-eps 1e-9]
gainsay run    --query q.cypher --graph graph.cypher       # execute one query on a graph
`gainsay gen    --schema schema.json --seed 1 --nodes 5     # print a random graph as CREATE script
gainsay batch  pairs.jsonl --out results.jsonl [--jobs N]  # dataset labeling
gainsay validate --engine bolt://localhost:7687            # executor vs real engine (feature `engines`)
```

**Exit codes:** `0` no difference found · `1` counterexample found · `2` unsupported/parse error · `3` inconclusive.

**Text output for a counterexample:**
```
COUNTEREXAMPLE  (class: MissingRows, seed 42, trial 311, shrunk 9→3 nodes)

Graph (paste into Neo4j / Memgraph):
  CREATE (a:Person {name:'x'}), (b:Person {name:'x'}), (a)-[:KNOWS]->(b);

Reference result (1 row):        Candidate result (0 rows):
  | count |                       | count |
  | 1     |                       | (empty)

Hint (heuristic): DirectionSuspect — flipping the edge direction in the candidate removes the difference.
Reproduce: gainsay check --ref ... --cand ... --seed 42
```

**JSON output** must be stable and versioned (`"schema_version": 1`) with fields: `verdict`, `class`, `graph` (nodes/edges + CREATE script), `ref_result`, `cand_result`, `hints`, `stats` (trials, coverage, seed, timings).

## 11. Testing strategy

1. **Unit tests** per crate.
2. **Parser:** `proptest` round-trip (parse → print → parse equals AST); `cargo-fuzz` target for the parser and executor (no panics, ever).
3. **TCK runner** (section 5): tracked pass rate; regression-gated in CI.
4. **Known-answer corpus** (`tests/corpus/`): hand-written pairs with expected verdicts. Must include at least: direction flip, missing `DISTINCT`, `MATCH` vs `OPTIONAL MATCH`, wrong aggregation grouping, null-in-`WHERE`, relationship-uniqueness difference, `count(*)` vs `count(x)`, `ORDER BY` + `LIMIT` ties (expect `Inconclusive`), and several truly equivalent pairs (expect `NoDifferenceFound`; false positives are bugs).
5. **Determinism test:** same seed and config → identical verdict and identical shrunk graph, run twice, also with different `--jobs`.
6. **Real-engine cross-check** (optional feature): random corpus vs Neo4j or Memgraph.

## 12. Dataset deliverable

1. Collect public text-to-Cypher gold queries (e.g. Neo4j's text2cypher datasets on Hugging Face; **verify each dataset's license** before redistributing).
2. For each gold query, have an LLM generate (a) equivalent rewrites and (b) plausible-but-wrong variants.
3. Run `gainsay batch` on all pairs. Store: pair, verdict, class, shrunk witness graph, hints.
4. **Hand-verify a random sample of ~100** pairs, especially every `NoDifferenceFound` that was labeled "wrong" by the LLM (these are either missed bugs or true equivalences) and report the tool's measured precision.
5. Publish as JSONL with a datasheet (sources, licenses, labeling method, known limitations).

## 12b. Optional benchmark against prior work
If GraphQE's 148-pair set (CyEqSet) is publicly available, run Gainsay on it and report: how many equivalent pairs it correctly leaves alone, and how many non-equivalent pairs it refutes. Different goals (refute vs prove), so frame this as a comparison, not a contest.

## 13. Milestones and acceptance criteria

| # | Milestone | Done when |
|---|-----------|-----------|
| M0 | Repo + this spec + CI (fmt, clippy `-D warnings`, test on ubuntu + windows) | CI green on an empty workspace |
| M1 | `gainsay-graph`: model, CREATE-script printer + parser | Round-trip tests pass for 50 random graphs |
| M2 | `gainsay-parse`: lexer, parser, pretty-printer, `Unsupported` errors | Round-trip proptest passes; fuzzer runs 10 min with no panic |
| M3 | `gainsay-exec` + TCK runner | TCK subset pass rate recorded; every skip has a reason; semantics checklist (section 3) each has ≥1 passing test |
| M4 | `gainsay-gen`: inference, pools, three modes | Reproducible from seed; generator unit tests cover self-loops, parallel edges, nulls |
| M5 | `gainsay-diff` + `gainsay-core` search loop | Known-answer corpus: all expected verdicts match |
| M6 | `gainsay-shrink` | Shrunk graphs are ≤ 4 nodes on 90% of corpus counterexamples; deterministic |
| M7 | CLI, JSON schema v1, exit codes, README with 3 striking demos | `cargo install --path` works; demos reproduce |
| M8 | Real-engine adapter + `validate` | Zero unexplained disagreements on 5,000 generated queries/graphs, or each is filed as an executor bug and fixed |
| M9 | Dataset + datasheet + benchmark write-up | Published; sample precision reported |
| M10 | Release: crates.io, GitHub release binaries, short blog post | Tagged `v0.1.0` |

**MVP shortcut (if you want a demo fast):** build M1, M2 (pattern + `WHERE` + `RETURN` + `count` only), M3 (minimal), M5, M6 and a bare CLI. Everything else follows.

## 14. Common pitfalls

- **Trusting your executor too early.** Validate against the TCK and a real engine first.
- **Empty-result blindness.** If both queries return nothing on every graph, you learned nothing. Use query-guided generation and report coverage.
- **False mismatches from nondeterminism** (`LIMIT` with ties, unordered results). Return `Inconclusive`, never a mismatch.
- **Id-dependent results.** `id(n)` differs across engines; if a query returns ids, compare only within Gainsay's own graphs and warn.
- **Float and NaN comparison.** Define a total order once and reuse it.
- **Unbounded variable-length paths** on cyclic graphs. Cap and report the cap.
- **Claiming equivalence.** The word "equivalent" must never appear in output. Use "no difference found".
- **Scope creep** into GQL, writes, or a GUI before M10.

## 15. Rules for the AI coding agent

1. Work milestone by milestone. Do not start the next until the current acceptance criteria pass.
2. Write tests first for semantics-heavy code (executor, diff, shrinker).
3. `#![forbid(unsafe_code)]`; `cargo clippy -- -D warnings`; `cargo fmt --check` in CI.
4. No panics on user input. All failures are typed errors.
5. Determinism everywhere (ordered maps, seeded RNG, fixed iteration order).
6. When semantics are unclear, look up the openCypher TCK scenario; if no scenario covers it, add the case to the "open questions" list in `docs/OPEN_QUESTIONS.md` instead of guessing.
7. Keep `SUPPORTED.md` and `tests/tck/REPORT.md` up to date with every change.
8. Commit small; one logical change per commit.

## 16. Release checklist

- License: Apache-2.0 (or MIT/Apache-2.0 dual).
- README: one-paragraph pitch, install, three counterexample demos, a "what it does NOT do" section (no proofs, read-only subset), link to the dataset.
- CI on ubuntu and windows; prebuilt release binaries.
- `cargo publish` in dependency order (`graph`, `parse`, `exec`, `gen`, `diff`, `shrink`, `core`, `cli`); verify crate names first.
- Short write-up: the problem, the approach (refute not prove), results on the dataset, limitations.
