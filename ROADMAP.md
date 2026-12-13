# Roadmap

Gainsay today refutes Cypher query equivalence: it parses an openCypher
subset, executes it on an in-memory property graph, generates small random
graphs, and shrinks counterexamples to a minimal witness. The executor
passes the vendored openCypher TCK subset (2430/2430 scenarios, 160
feature files) and all eight crates are published at 0.2.1.

## Done

- **Core pipeline** - `gainsay check` end to end: parse, schema inference,
  exhaustive-small + seeded random generation, differential execution,
  delta-debugging shrink, mismatch classification, JSON v1 output.
- **Executor breadth** - writes (`CREATE`/`MERGE`/`SET`/`DELETE`), `UNION`,
  temporal literals, regex, `FOREACH`, `EXISTS {}`, map projection,
  point/distance - all behind typed `Unsupported` errors, never
  approximations.
- **TCK conformance gate** - vendored `.feature` corpus with a Gherkin
  runner; `tests/tck/REPORT.md` regenerates each run and CI fails on
  regressions.
- **Agent skill** - `skills/gainsay/SKILL.md` teaches coding agents to run
  equivalence checks through the CLI.
- **Release v0.2.1** - eight crates on crates.io, `cargo install
  gainsay-cli`, CI on ubuntu + windows (fmt, clippy `-D warnings`, test).

## Planned (open)

- **Real-engine adapter (`gainsay-engines`)** - spec milestone M8. The
  crate is a 4-line stub; `gainsay validate --engine bolt://...` prints
  "requires the `engines` feature (not built)". Bolt adapter for
  Neo4j/Memgraph, then the acceptance bar: zero unexplained disagreements
  on 5,000 generated queries/graphs.
- **Dataset deliverable (M9)** - collect public text-to-Cypher gold
  queries, generate equivalent + plausible-wrong variants, run
  `gainsay batch`, hand-verify ~100 pairs, publish JSONL + datasheet.
  `--schema` is accepted by the CLI but is a no-op until schema merging
  lands with this milestone.
- **Heuristic hints (spec 8.3)** - after a mismatch, try cheap candidate
  mutations (flip edge direction, toggle `DISTINCT`, `MATCH` vs
  `OPTIONAL MATCH`, drop a label filter) and report `DirectionSuspect` /
  `DistinctSuspect` / `OptionalSuspect` / `LabelSuspect`. High value for
  the dataset; currently unimplemented.
- **Query shrinking** - `gainsay-shrink` only shrinks graphs
  (`shrink_graph`). Spec calls for shrinking the candidate query text too
  (remove a clause, simplify a predicate) while preserving the mismatch.

## Ideas for contributors (unstarted)

### Trust and correctness

- **Fuzz targets** - spec section 11 asks for `cargo-fuzz` on the parser
  and executor ("no panics, ever"). No `fuzz/` directory exists yet.
  `#![forbid(unsafe_code)]` is already in place, so this is pure harness
  work: `cargo fuzz init` + two targets feeding arbitrary bytes through
  `gainsay_parse` and `exec_query`.
- **Parser round-trip proptest** - parse → pretty-print → parse must
  yield an equal AST. The pretty-printer exists for witness output; this
  is the test that keeps it honest.
- **Determinism across `--jobs`** - spec requires identical verdicts and
  identical shrunk graphs regardless of rayon worker count. Worth a
  dedicated test that runs the same seed at `--jobs 1` and `--jobs 16`.
- **TCK subset expansion** - 160 feature files are vendored; the full
  openCypher TCK has more. Grow the subset clause-by-clause, keeping the
  skip-reason list in `SUPPORTED.md` exact.
- **`tests/corpus/` is empty** - the spec's known-answer corpus (direction
  flip, missing `DISTINCT`, `count(*)` vs `count(x)`, `ORDER BY`+`LIMIT`
  ties → `Inconclusive`, truly-equivalent pairs) currently lives only in
  unit tests. Promote the important pairs to files so they can be run as
  a regression gate and reused by the dataset pipeline.

### Analysis depth

- **Coverage reporting** - `gainsay-core` computes a coverage fraction
  but the spec wants per-clause exercise tracking ("87% of clauses
  produced rows") so weak `NoDifferenceFound` verdicts are visible.
  Surface it in text + JSON output.
- **Witness quality** - shrunk graphs are ≤4 nodes on most corpus cases;
  try value simplification passes (ints toward 0/1, strings toward
  `"a"`) and node merging for identical label/property sets to push
  witnesses smaller.
- **Multi-pair mode** - `gainsay check` takes exactly two queries.
  `gainsay batch` exists for files, but a `--ref-set` mode that checks
  one candidate against N references (or N candidates against one gold)
  would map directly onto text-to-Cypher eval harnesses.
- **Gainsay-vs-Gainsay** - run the tool on its own TCK-derived query
  pairs to dogfood the classifier; every `Inconclusive` found is either
  a tool bug or a documented nondeterminism case.

### Engines and ecosystem

- **`gainsay-engines` Bolt adapter** - see Planned. Start with a minimal
  Neo4j driver over Bolt (the `boltr` crate is already in Strand's dep
  tree for reference) behind the existing cargo feature; Memgraph second.
- **`gainsay validate`** - blocked on the adapter; once live, run a
  generated corpus against both the in-memory executor and the real
  engine and diff row-for-row. This is the spec's M8 gate.
- **WASM/browser demo** - `gainsay-core` + `gainsay-graph` are pure Rust
  with no I/O; a `wasm-pack` build could power a playground page where
  users paste two queries and watch a counterexample appear. Good demo
  surface for the write-up.
- **Editor/agent integration** - the SKILL.md covers agents; an LSP-ish
  or CI-comment bot that runs `gainsay check` on query pairs in PRs
  (text-to-Cypher pipelines produce exactly these pairs) is a natural
  next step.
- **GQL port** - spec lists GQL as a non-goal for v1, but the architecture
  (parse → exec → gen → shrink → diff) is language-agnostic. A
  `gainsay-gql` parse crate would test how much of the pipeline is
  actually Cypher-specific.

### Dataset and research

- **CyEqSet / GraphQE comparison** - spec section 12b: run Gainsay on the
  148-pair CyEqSet if it's public, report how many non-equivalent pairs
  it refutes. Frame as refute-vs-prove comparison, not a contest.
- **LLM-variant labeling study** - generate wrong-but-plausible query
  variants with an LLM at scale, measure Gainsay's catch rate per
  mutation class (direction, DISTINCT, OPTIONAL, labels, aggregation).
  This *is* the dataset paper's core table.
- **Precision report** - hand-verify ~100 pairs per spec, publish the
  measured precision of `Counterexample` vs `NoDifferenceFound` verdicts.
  Every false `NoDifferenceFound` on a truly-different pair is a tool
  bug worth filing.
- **Shrink-quality metrics** - publish average witness size before/after
  shrinking per mutation class; it's a selling point ("the bug in 3
  nodes").

### Distribution

- **Release binaries + install scripts** - crates.io works, but Strand's
  `release.yml` matrix (cargo-dist style per-platform binaries) is the
  model to copy for `gainsay`.
- **Homebrew / winget / scoop** - once binaries exist.
- **Docker image for `validate`** - the engines milestone wants CI to run
  Neo4j/Memgraph; a compose file or devcontainer beats bespoke setup.
- **`gainsay explain`** - a subcommand that prints *why* a verdict
  happened in prose (which clause diverged, on which graph shape), aimed
  at users who won't read JSON.
