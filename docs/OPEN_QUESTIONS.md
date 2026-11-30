# Open questions (semantics we could not confirm)

Tracked per spec rule 6: when semantics are unclear and no TCK scenario
covers it, record here instead of guessing.

1. **Cross-type `ORDER BY`.** Our executor falls back to canonical
   `Value` order when `ord3` would error (e.g. node vs string). Neo4j
   defines a full type ordering for ORDER BY; WHERE `<` across types may
   behave differently. Needs TCK/engine verification.
2. **`min`/`max` across mixed types.** Same ordering question.
3. **List/string out-of-bounds indexing.** We return NULL; Neo4j may
   error. TCK pending.
4. **`{prop: null}` in patterns.** We match absent-or-null properties.
   Neo4j behavior for explicit null in a property map needs verification.
5. **`UNWIND null`.** We produce zero rows. Neo4j may produce one row
   with null or error - verify.
6. **`sum`/`avg`/`min`/`max`/`collect` of empty input.** We return NULL
   (collect -> []). Neo4j `sum()` of empty may be 0 - verify against TCK.
7. **`toString(null)`.** We return NULL. Neo4j may return "null".
8. **Undirected var-length self-loops.** Whether `-[*]-` counts a self-loop
   once or twice; our adjacency dedups by edge id.
9. **`ORDER BY` in `WITH` referencing pre-WITH variables.** We evaluate
   order keys on incoming bindings (permissive). Neo4j scoping may differ.
10. **Duplicate column names.** Positional comparison ignores names by
    default; `--strict-columns` exists but real engines auto-dedup names.
11. **Float formatting in `toString`.** Rust `{}` vs Neo4j formatting may
    differ (e.g. `1.0` vs `1.0`, exponents).
12. **`count(DISTINCT *)`** - rejected as unusual; Neo4j errors too but
    wording may differ.
