# Supported Cypher subset (v1)

This file lists exactly what the Gainsay parser and executor support.
Anything not listed returns `Unsupported(<feature>)`; nothing is silently
approximated. Updated with every change.

## Clauses

- `MATCH`, `OPTIONAL MATCH`, `WITH`, `UNWIND`, `RETURN`
- Comma-separated patterns in one `MATCH` (shared relationship-uniqueness
  scope per clause)
- `WHERE` on `MATCH` and `WITH`; `ORDER BY`, `SKIP`, `LIMIT` on `WITH`/`RETURN`
- `DISTINCT` on `WITH`/`RETURN` and inside aggregate calls

## Patterns

- Node variables, multiple labels `(n:A:B)`, inline property maps `{k: v}`
- Relationship variables, type alternation `[:A|B]`, inline props
- Directions: `->`, `<-`, undirected `-`
- Variable-length `*m..n`, `*m`, `*..n`, unbounded `*` (capped, default 6)
- Path variables `p = (a)-[r]->(b)`; `length(p)`, `nodes(p)`,
  `relationships(p)`
- Untyped relationships `(a)-->(b)`

## Expressions

- Literals: ints, floats, strings (single/double/backtick quotes), bools,
  null, lists
- Variables, property access `n.prop`, list indexing `l[i]`, string indexing
- Comparisons `= <> < <= > >=`, `IS [NOT] NULL`, `IN` / `NOT IN`
- `STARTS WITH`, `ENDS WITH`, `CONTAINS` (case-sensitive), negated forms
- Arithmetic `+ - * / %` (int division truncates; overflow/div-by-zero are
  typed errors), string `+` concat, list `+` concat
- Boolean `AND`/`OR`/`XOR`/`NOT` with three-valued (Kleene) logic
- `CASE [operand] WHEN ... THEN ... ELSE ... END`
- Parenthesized expressions; unary `-`

## Functions

Scalar: `size`, `coalesce`, `toInteger`, `toFloat`, `toString`, `id`,
`labels`, `type`, `length`, `nodes`, `relationships`

Aggregates (in `RETURN`/`WITH` only): `count` (incl. `count(*)`),
`sum`, `avg`, `min`, `max`, `collect`; `DISTINCT` inside aggregates.

## Semantics notes / known limitations

- Relationship uniqueness is per `MATCH` clause (across comma patterns);
  separate `MATCH` clauses may reuse relationships.
- `ORDER BY` uses Cypher ordering: numbers compare across int/float, NULL
  sorts last ascending; cross-type ordering falls back to a canonical order
  (open question - TCK pending).
- `min`/`max` aggregates use the same ordering rules.
- `sum`/`avg`/`min`/`max`/`collect` over an empty group yield NULL/empty.
- `UNWIND null` produces zero rows for that binding; `UNWIND` of a non-list
  is a type error.
- List/string out-of-bounds indexing yields NULL (open question).
- `WITH ... WHERE` sees only projected variables (Cypher scoping).
- `ORDER BY` may reference projection aliases (`RETURN x AS c ORDER BY c`);
  aliases inside larger expressions are not resolved.
- `id()` returns Gainsay's dense internal ids - engine-specific by nature.
- Parameters (`$param`), `=~` regex, `^` exponent: `Unsupported`.

## Explicitly unsupported

Writes (`CREATE`/`MERGE`/`SET`/`DELETE`/`REMOVE` inside queries), `CALL`,
procedures, `LOAD CSV`, GQL, Gremlin, APOC, existential subqueries
(`EXISTS { ... }` / `WHERE EXISTS (pattern)`), pattern comprehensions,
`FOREACH`, `UNION`, `STARTS WITH` on non-strings is a type error not a
silent false.
