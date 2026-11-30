# TCK conformance report

Runner: `crates/gainsay-exec/tests/tck.rs` (Gherkin-lite, no deps).
Features vendored under `tests/tck/features/` (read-only subset of
opencypher/openCypher TCK @ master): expressions/{boolean,null,comparison,
literals,list,string,mathematical,conditional,aggregation,precedence,
quantifier,pattern,path,graph} + clauses/{match,match-where,return,
return-orderby,return-skip-limit,with,with-where,with-orderBy,
with-skip-limit,unwind,union}.

Latest run: **476 pass / 0 fail / 641 skip** across 160 files, ~1100 scenarios.
Machine-readable detail: `tests/tck/REPORT.md` (regenerated each run).

## Skip reasons (by design)
- scenario outlines (~190), parameters, side effects, node/edge/path result
  cells (unrepresentable in scalar table comparison), map literals, temporal
  literals, quantifier expressions, list/pattern comprehensions, unsupported
  functions, write clauses.

## Real bugs found and fixed by the TCK
- var-length `*`/`*..` lower bound defaults to 1, not 0; `*..0` is empty
- constant grouping keys on empty tables (`count(a) > 0` -> 1 row)
- ORDER BY evaluates post-projection with alias shadowing; no longer a
  grouping key
- Cypher total order for ORDER BY/min/max: node<edge<list<path<string<bool<
  number(NaN max)<null, lists element-wise
- cross-type `<`/`>` predicates yield NULL, not a type error
- `IN` binds tighter than `=`; `a < b = c <> d` chains as pairwise AND
- OPTIONAL MATCH + WHERE that filters all matches null-extends the row
- `n['computedKey']` dynamic property access
- `expr:Label` label predicate expressions
- list `+` concatenation and scalar append/prepend
- hex/octal/binary integer literals, leading-dot floats, i64::MIN via
  unary minus, `\uXXXX`/`\UXXXXXXXX`/`\/`/`\b`/`\f` string escapes,
  float overflow error
- non-string operands to STARTS WITH/ENDS WITH/CONTAINS yield NULL
- negative SKIP/LIMIT now error instead of silently clamping
- compile-time validation: undefined variables, duplicate column names,
  WITH aliasing, aggregation in WHERE, relationship reuse in one pattern,
  path variables in scope, VariableTypeConflict (list/scalar vs entity
  reuse), AmbiguousAggregationExpression (non-grouping-key atoms in
  aggregating expressions), InvalidAggregation (unprojected aggregates in
  RETURN ORDER BY), DISTINCT restricting ORDER BY to projected columns,
  WITH ORDER BY restricted to projected names, `[rs*]` list-of-rels

## Runner fixes
- `Given any graph` now builds a canonical non-empty graph (was empty,
  masking runtime type errors)
- Gherkin table cells unescape `\\` and `\|`
- `Background:` blocks are applied to every scenario
- `start` removed from reserved words (TCK uses it as an identifier)
