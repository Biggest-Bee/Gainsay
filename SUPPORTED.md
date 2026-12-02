# Supported Cypher subset

This file lists exactly what the Gainsay parser and executor support.
Anything not listed returns `Unsupported(<feature>)`; nothing is silently
approximated. Updated with every change.

Conformance: the vendored openCypher TCK subset under `tests/tck/features/`
(160 files) passes **2430/2430 scenarios, 0 fail, 0 skip** - see
`tests/tck/REPORT.md` (regenerated each run) and `docs/TCK_REPORT.md`.

## Clauses

- `MATCH`, `OPTIONAL MATCH`, `WITH`, `UNWIND`, `RETURN`
- `CREATE`, `MERGE` (single pattern), `SET` (prop set/`+=`/remove),
  `DELETE`/`DETACH DELETE` - via `exec_query_mut`/`exec_script`
- Comma-separated patterns in one `MATCH` (shared relationship-uniqueness
  scope per clause)
- `WHERE` on `MATCH` and `WITH`; `ORDER BY` (incl. `ASC`/`DESC`/
  `ASCENDING`/`DESCENDING`), `SKIP`, `LIMIT` on `WITH`/`RETURN`
- `DISTINCT` on `WITH`/`RETURN` and inside aggregate calls
- `UNION` / `UNION ALL` (mixed UNION/UNION ALL is rejected)
- `*` star projection in `RETURN`/`WITH`
- Queries may end in a write clause (unit result)
- `;`-separated setup scripts via `exec_script`

## Patterns

- Node variables, multiple labels `(n:A:B)`, inline property maps `{k: v}`
- Relationship variables, type alternation `[:A|B]`, inline props
- Directions: `->`, `<-`, undirected `-`, bidirectional `<-[r]->`
- Variable-length `*m..n`, `*m`, `*..n`, unbounded `*` (capped, default 6)
- Path variables `p = (a)-[r]->(b)`; `length(p)`, `nodes(p)`,
  `relationships(p)`
- Untyped relationships `(a)-->(b)`
- Pattern predicates `((a)-[r]->(b))` and `WHERE EXISTS`-style pattern
  expressions are NOT supported; parenthesized pattern expressions in
  `WHERE` are supported where openCypher allows them
- No var-length `*` ranges in `CREATE`/`MERGE` patterns

## Expressions

- Literals: ints (incl. hex/octal/binary, i64::MIN), floats (incl. `.5`,
  `1e400` overflow error), strings (single/double/backtick quotes, `\uXXXX`,
  `\UXXXXXXXX`, `\/`, `\b`, `\f` escapes), bools, null, lists, maps
  `{k: v}`, list slices `l[a..b]`
- Variables, property access `n.prop`, dynamic access `n['key']`,
  list indexing `l[i]`, string indexing errors (type error per TCK)
- Comparisons `= <> < <= > >=` (chained per TCK), `IS [NOT] NULL`,
  `IN` / `NOT IN` (binds tighter than `=`)
- `STARTS WITH`, `ENDS WITH`, `CONTAINS` (case-sensitive; non-string
  operands yield NULL), negated forms
- Arithmetic `+ - * / % ^` (right-assoc `^`, unary minus binds tighter;
  int division truncates; overflow/div-by-zero are typed errors),
  string `+` concat, list `+` concat/append
- Temporal arithmetic: `temporal +/- duration`, `duration +/- duration`
- Boolean `AND`/`OR`/`XOR`/`NOT` with three-valued (Kleene) logic
- `CASE [operand] WHEN ... THEN ... ELSE ... END`
- Parenthesized expressions; unary `-`
- List comprehensions `[x IN list | expr]` and `[x IN list WHERE p | expr]`
- Pattern comprehensions `[(a)-[r]->(b) | expr]`
- Quantifiers `ALL(x IN list WHERE p)`, `ANY`, `NONE`, `SINGLE`
- Label predicate `expr:Label` on nodes and relationships
- Parameters `$name` / `$1` via `ExecConfig::params`

## Functions

Scalar: `size`, `coalesce`, `toInteger`, `toFloat`, `toString`, `id`,
`labels`, `type`, `length`, `nodes`, `relationships`, `abs`, `sqrt`, `ceil`,
`floor`, `round`, `sign`, `exp`, `log`, `log10`, `sin`, `cos`, `tan`,
`asin`, `acos`, `atan`, `atan2`, `sinh`, `cosh`, `tanh`, `degrees`,
`radians`, `pi`, `e`, `rand`, `range`, `head`, `tail`, `last`, `keys`,
`values`, `properties`, `reverse`, `toLower`, `toUpper`, `substring`,
`split`, `replace`, `trim`, `ltrim`, `rtrim`, `left`, `right`

Temporal: `date`, `time`, `localtime`, `localdatetime`, `datetime`,
`duration` (map-argument constructors; zoned types compare by UTC instant)

Aggregates (in `RETURN`/`WITH` only): `count` (incl. `count(*)`),
`sum`, `avg`, `min`, `max`, `collect`, `percentileCont`, `percentileDisc`,
`stdev`, `stdevP`; `DISTINCT` inside aggregates.

## Semantics notes / known limitations

- Relationship uniqueness is per `MATCH` clause (across comma patterns);
  separate `MATCH` clauses may reuse relationships.
- `ORDER BY` uses Cypher ordering: node<edge<list<path<string<bool<
  number(NaN max)<temporal<null; cross-type `<`/`>` predicates yield NULL.
- `min`/`max` aggregates use the same ordering rules.
- `sum`/`avg`/`min`/`max`/`collect` over an empty group yield NULL/empty.
- `UNWIND null` produces zero rows for that binding; `UNWIND` of a non-list
  is a type error.
- List out-of-bounds indexing yields NULL; string indexing is a type error.
- `WITH ... WHERE` sees only projected variables (Cypher scoping).
- `ORDER BY` may reference projection aliases (`RETURN x AS c ORDER BY c`);
  aliases inside larger expressions are not resolved.
- `id()` returns Gainsay's dense internal ids - engine-specific by nature.
- Deleted entities (via `DELETE`) stay readable through bound variables
  (`type()`, `id()` work; property access and `labels()` error with
  `DeletedEntityAccess`) but are excluded from further `MATCH` enumeration.
- Neo4j cannot store bare `null` property values; `SET x.p = null` removes
  the property, and CREATE/MERGE prop maps drop null values.
- `rand()` is a seeded PRNG (deterministic per query, not crypto-random).

## Explicitly unsupported

`CALL`/procedures (including `CALL { ... }` unit subqueries), `LOAD CSV`,
GQL, Gremlin, APOC, `char_length`, `character_length`, `EXPLAIN`/`PROFILE`.

`EXISTS { ... }` subqueries support read-only clauses (MATCH, UNWIND,
WITH, RETURN, UNION); write clauses inside are rejected. `distance()` uses
a spherical haversine for WGS84 points (Neo4j uses a more precise geodesic,
so metre-level results may differ slightly).
