---
name: gainsay
description: Check whether two Cypher queries are equivalent by hunting for counterexample graphs, or run a Cypher query against a small hand-written graph - fully offline. Use when asked if a rewritten/optimized query returns the same results as the original, to verify a Cypher refactor, or to execute a query in the supported subset. Do not use for large production graphs or full openCypher - this is a bounded fuzzer and a subset engine, not a database.
---

# Gainsay

Gainsay is an offline Cypher toolkit with two jobs:

1. **Differential checker** - given a reference query and a candidate
   (rewritten/optimized) query, it generates thousands of small random
   graphs and compares results. A difference is a real counterexample.
2. **Subset executor** - runs a Cypher query against a small graph file
   you provide, for testing or exploration.

No LLM, no API keys, no network. Everything is deterministic per seed.

## Install

```bash
cargo install gainsay-cli   # installs the `gainsay` binary
```

## Commands

| Command | What it does |
|---|---|
| `gainsay check --ref ref.cypher --cand cand.cypher` | Hunt for a graph where the two queries differ. The main command. |
| `gainsay run --query q.cypher --graph g.cypher` | Execute one query on one graph file, print the result table. |
| `gainsay gen --schema schema.json --seed N --nodes N` | Print a generated CREATE-script graph (deterministic per seed/trial). |
| `gainsay batch pairs.jsonl --out results.jsonl` | Run `check` over many `{"ref","cand"}` pairs. |
| `gainsay validate --engine bolt://...` | Validate against a live engine - NOT built (needs the `engines` feature). |

`check` options: `--trials N` (default 20000), `--max-nodes N` (default 8),
`--seed N` (default 42), `--jobs N`, `--timeout-ms N`, `--format text|json`,
`--strict-columns`, `--float-eps x`, `--guided-frac x`.

## Exit codes for `check`

- `0` - NO DIFFERENCE FOUND (bounded search only - not a proof)
- `1` - COUNTEREXAMPLE found (the queries differ; see below)
- `2` - unsupported feature or parse error in either query
- `3` - inconclusive

## Graph files

Graph files are CREATE scripts - the same syntax Neo4j accepts:

```cypher
CREATE (:Person {name: 'Ada', age: 36})-[:KNOWS {since: 2019}]->(:Person {name: 'Bob'}),
       (:City {name: 'Paris'});
```

One `CREATE` statement with comma-separated patterns (the form
`to_create_script` emits). Temporal values use function form:
`date({year: 2020, month: 1, day: 15})`, `duration({days: 3})`.

## Query subset

Queries must stay inside the supported subset - see `SUPPORTED.md` in
the repo for the exact list. Highlights: `MATCH`/`OPTIONAL MATCH`,
`WITH`,`UNWIND`, `RETURN`, write clauses (`CREATE`/`MERGE`/`SET`/
`DELETE` via the library API), patterns with labels/props/var-length,
expressions incl. maps, lists, comprehensions, quantifiers, temporal
functions, and a large scalar/math function set. Unsupported syntax
returns exit 2, not a wrong answer.

## Interpreting a counterexample

On exit 1 the output prints:

- the counterexample **graph as a CREATE script** - paste it into
  Neo4j/Memgraph or feed it to `gainsay run --graph` to inspect
- both queries' result tables side by side
- a **reproduce command** with the exact `--seed`

When reporting to the user, quote the counterexample graph verbatim -
it is the proof. Always mention the seed so the finding is reproducible.

## Agent workflow

For "are these two queries equivalent?" or "did my rewrite change
semantics?":

```bash
gainsay check --ref original.cypher --cand rewritten.cypher --seed 42
```

- Exit 1: report the counterexample graph + both results. The
  candidate is WRONG - do not claim equivalence.
- Exit 0: report "no difference found in N graphs" - explicitly caveat
  that bounded random search is not a proof.
- Exit 2: the query uses unsupported syntax; say which feature and
  either simplify the query or report the gap honestly.

For "what does this query return?": write the graph to `g.cypher`,
then `gainsay run --query q.cypher --graph g.cypher`.

## Honest limitations

- Subset engine, not full openCypher: no `CALL`/procedures, `LOAD CSV`,
  regex `=~`, `FOREACH`, `EXISTS {}` subqueries, temporal literals
  (function forms work), `timestamp()`/`point()`/`randomUUID()`.
- `check` is randomized bounded search (default 20k trials, <=8 nodes):
  exit 0 means "no counterexample found", never "proven equivalent".
- `batch` input is JSONL: `{"ref": "MATCH ...", "cand": "MATCH ..."}`.
- `gen` needs a schema JSON: `{"labels": [...], "rel_types": [...],
  "node_props": {"k": {"kind": "int|string|float|bool", "pool": [...]}},
  "edge_props": {...}}` - missing sections default to empty.
