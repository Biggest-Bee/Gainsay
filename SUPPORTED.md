# Supported Cypher subset (v1)

This file lists exactly what the Gainsay parser and executor support.
Anything not listed returns `Unsupported(<feature>)`; nothing is silently
approximated. Updated with every change.

## Status: not yet implemented (M2 pending)

Planned subset (see spec section 4.2):

- Clauses: `MATCH`, `OPTIONAL MATCH`, `WITH`, `UNWIND`, `RETURN`
- Patterns: node/rel variables, labels, rel types (`|` alternation),
  variable-length `*m..n`, inline property maps
- Expressions: literals, vars, property access, comparisons, `AND`/`OR`/`NOT`/`XOR`,
  `IS [NOT] NULL`, `IN`, `STARTS WITH`/`ENDS WITH`/`CONTAINS`, arithmetic,
  `CASE`, list literals, function calls
- Functions: `count`, `sum`, `avg`, `min`, `max`, `collect`, `size`, `coalesce`,
  `toInteger`, `toFloat`, `toString`, `id`, `labels`, `type`, `length`,
  `nodes`, `relationships`

Explicitly unsupported: writes (`CREATE`/`MERGE`/`SET`/`DELETE` in queries),
`CALL`, GQL, Gremlin.
