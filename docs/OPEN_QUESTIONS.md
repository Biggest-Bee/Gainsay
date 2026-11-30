# Open questions (semantics we could not confirm)

Tracked per spec rule 6: when semantics are unclear and no TCK scenario
covers it, record here instead of guessing. Items resolved by the TCK
runner work have been removed.

1. **List/string out-of-bounds indexing.** We return NULL; Neo4j may
   error. TCK pending.
2. **`{prop: null}` in patterns.** We match absent-or-null properties.
   Neo4j behavior for explicit null in a property map needs verification.
3. **`UNWIND null`.** We produce zero rows. Neo4j may produce one row
   with null or error - verify.
4. **`sum`/`avg`/`min`/`max`/`collect` of empty input.** We return NULL
   (collect -> []). Neo4j `sum()` of empty may be 0 - verify against TCK.
5. **`toString(null)`.** We return NULL. Neo4j may return "null".
6. **Undirected var-length self-loops.** Whether `-[*]-` counts a self-loop
   once or twice; our adjacency dedups by edge id.
7. **Duplicate column names.** Positional comparison ignores names by
   default; `--strict-columns` exists but real engines auto-dedup names.
8. **Float formatting in `toString`.** Rust `{}` vs Neo4j formatting may
    differ (e.g. `1.0` vs `1.0`, exponents).
9. **`count(DISTINCT *)`** - rejected as unusual; Neo4j errors too but
    wording may differ.
10. **`[rs*]` where `rs` is a runtime list of relationships.** Validation
    accepts it; executor support for list-valued rel vars in var-length
    patterns is only partially verified (one TCK scenario passes).
11. **Variables inside ORDER BY aggregate args.** We require them to be
    entity-typed (node/edge/path) vars bound before the clause; UNWIND
    vars are `Other` and may be wrongly rejected - no TCK scenario covers
    `ORDER BY agg(unwound_var)` yet.
