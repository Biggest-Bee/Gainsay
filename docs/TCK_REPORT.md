# TCK conformance report

Runner: `crates/gainsay-exec/tests/tck.rs` (Gherkin-lite, no deps).
Features vendored under `tests/tck/features/` (read-only subset of
opencypher/openCypher TCK @ master): expressions/{boolean,null,comparison,
literals,list,string,mathematical,conditional,aggregation,precedence,
quantifier,pattern,path,graph} + clauses/{match,match-where,return,
return-orderby,return-skip-limit,with,with-where,with-orderBy,
with-skip-limit,unwind,union}.

Latest run: **451 pass / 34 fail / 632 skip** across 160 files, ~1100 scenarios.
Machine-readable detail: `tests/tck/REPORT.md` (regenerated each run).

## Skip reasons (by design)
- scenario outlines (~190), parameters, side effects, node/edge/path result
  cells (unrepresentable in scalar table comparison), map literals, temporal
  literals, quantifier expressions, list comprehensions/slices, unsupported
  functions, write clauses.

## Real bugs found and fixed by the TCK
- var-length `*`/`*..` lower bound defaults to 1, not 0; `*..0` is empty
- constant grouping keys on empty tables (`count(a) > 0` -> 1 row)
- ORDER BY evaluates post-projection with alias shadowing; no longer a
  grouping key
- Cypher total order for ORDER BY/min/max: node<edge<list<path<string<bool<
  number(NaN max)<null, lists element-wise
- cross-type `<`/`>` predicates yield NULL, not a type error
- `n['computedKey']` dynamic property access
- `expr:Label` label predicate expressions
- list `+` concatenation and scalar append/prepend
- hex/octal/binary integer literals, leading-dot floats, float overflow error
- negative SKIP/LIMIT now error instead of silently clamping
- compile-time validation: undefined variables, duplicate column names,
  WITH aliasing, aggregation in WHERE, relationship reuse in one pattern,
  path variables in scope

## Known remaining gaps (34 fails)
- AmbiguousAggregationExpression subtleties in ORDER BY containing
  aggregates mixed with non-aggregate parts
- InvalidArgumentType for type()/length()/size() called on wrong value
  kinds (currently return rows instead of erroring)
- i64::MIN literal edge, unicode escape forms, a few mixed-type
  min/max and operator-chain mismatches under investigation
- pattern comprehensions (parse error, should be Unsupported)
