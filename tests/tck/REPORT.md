# openCypher TCK status

The spec (section 5, milestone M3) calls for vendoring a subset of the
openCypher TCK `.feature` files plus a Gherkin runner.

## Current status: NOT YET DONE

What exists instead: `crates/gainsay-exec/tests/exec.rs` - 18 semantics
tests covering every item of the spec section-3 checklist:

- relationship uniqueness within one MATCH clause (incl. comma patterns)
- bag semantics + DISTINCT
- three-valued logic (NULL comparisons, Kleene AND/OR, IS NULL)
- missing property = NULL
- implicit-grouping aggregation (count/sum/collect, null-skipping)
- OPTIONAL MATCH null-extension
- direction semantics (out/in/both, undirected multiplicity)
- var-length paths with cap
- ORDER BY + SKIP + LIMIT
- typed errors (div-by-zero, overflow, type errors) - never panics

## Known gaps vs real TCK

- No Gherkin runner; TCK graph-description language not implemented.
- Ordering/null-ordering details marked as open questions in
  docs/OPEN_QUESTIONS.md pending TCK verification.
- Real-engine cross-check (gainsay-engines, Bolt) not implemented.

This is the biggest known correctness risk: the executor is self-consistent
but not yet validated against the reference TCK or a real engine.
