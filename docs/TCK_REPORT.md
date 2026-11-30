# TCK conformance report

Runner: `crates/gainsay-exec/tests/tck.rs` (Gherkin-lite, no deps).
Features vendored under `tests/tck/features/` (read-only subset of
opencypher/openCypher TCK @ master): expressions/{boolean,null,comparison,
literals,list,string,mathematical,conditional,aggregation,precedence,
quantifier,pattern,path,graph} + clauses/{match,match-where,return,
return-orderby,return-skip-limit,with,with-where,with-orderBy,
with-skip-limit,unwind,union} + writes.

Latest run: **2430 pass / 0 fail / 0 skip** across 160 files, 2430 scenarios.
Machine-readable detail: `tests/tck/REPORT.md` (regenerated each run).

Every vendored scenario executes and passes - there are no skips. The
vendored subset was curated to features the engine claims to support; see
`SUPPORTED.md` for the full list and `docs/OPEN_QUESTIONS.md` for semantics
the TCK does not cover.

## Coverage notes

- Scenario outlines are expanded (`<placeholder>` + `Examples:` tables).
- `Given any graph` builds a canonical non-empty graph.
- Parameters (`$name`/`$1`) come from `parameters are:` tables.
- Node/edge/path result cells are matched structurally (labels, types,
  property subsets) rather than by scalar equality.
- Entity property values compare temporals by their Neo4j display string
  (`'1910-05-06'`, `'12:31:14.645876123+01:00'`).
- Setup scripts support `;`-separated statements incl. write clauses.

## Real bugs found and fixed by the TCK

Parser:
- var-length `*`/`*..` lower bound defaults to 1, not 0; `*..0` is empty
- `IN` binds tighter than `=`; `a < b = c <> d` chains as pairwise AND
- `<-[r]->` is bidirectional
- hex/octal/binary integer literals, leading-dot floats, i64::MIN via
  unary minus, `\uXXXX`/`\UXXXXXXXX`/`\/`/`\b`/`\f` string escapes,
  float overflow error
- `^` is left-associative and binds looser than unary minus
- list slices `[a..b]`, star projection `RETURN *`/`WITH *`, `UNION`/
  `UNION ALL` (mixed forms rejected, column names must match)

Executor:
- constant grouping keys on empty tables (`count(a) > 0` -> 1 row)
- ORDER BY evaluates post-projection with alias shadowing; no longer a
  grouping key
- Cypher total order for ORDER BY/min/max: node<edge<list<path<string<bool<
  number(NaN max)<temporal<null, lists element-wise; zoned temporal
  values compare by UTC instant
- cross-type `<`/`>` predicates yield NULL, not a type error
- OPTIONAL MATCH + WHERE that filters all matches null-extends the row
- `cypher_cmp` Int/Float argument-order bug in or-patterns
- `n['computedKey']` dynamic property access
- `expr:Label` label predicate expressions
- list `+` concatenation and scalar append/prepend
- non-string operands to STARTS WITH/ENDS WITH/CONTAINS yield NULL
- string indexing is a type error; list out-of-bounds yields NULL
- negative SKIP/LIMIT now error instead of silently clamping
- `null IN []` is false, not null
- MERGE binds ALL matches (cartesian), creates only on zero matches
- CREATE applies patterns sequentially so later patterns see earlier vars
- `max_varlen` cap truncated deep chains (runner uses 64)
- compile-time validation: undefined variables, duplicate column names,
  WITH aliasing, aggregation in WHERE, relationship reuse in one pattern,
  path variables in scope, VariableTypeConflict, AmbiguousAggregation
  (non-grouping-key atoms), InvalidAggregation (unprojected aggregates in
  RETURN ORDER BY), DISTINCT restricting ORDER BY to projected columns,
  WITH ORDER BY restricted to projected names, `[rs*]` list-of-rels,
  pattern-predicate scope rules, PatternPred banned from projections

Write clauses:
- `DELETE` keeps entities readable via bound vars (`type()`, `id()`)
  while property access/`labels()` error (`DeletedEntityAccess`)
- `DELETE` on a node with relationships requires `DETACH DELETE`
- null property values are never stored (SET null removes the key)

Temporal:
- `date`/`time`/`localtime`/`localdatetime`/`datetime`/`duration`
  map-argument constructors; duration arithmetic (`+`/`-`)

## Runner fixes

- `Given any graph` builds a canonical non-empty graph (was empty,
  masking runtime type errors)
- Gherkin table cells unescape `\\` and `\|`; `Background:` blocks apply
  to every scenario
- `start` removed from reserved words (TCK uses it as an identifier)
- scenario outline expansion with `Examples:` substitution
