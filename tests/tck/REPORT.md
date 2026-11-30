# TCK subset report

- files: 160
- scenarios: pass=451 fail=34 skip=632

## Skip reasons

- create script error: 26
- parameters: 25
- scenario outline: 193
- unrepresentable cell '(: 129
- unrepresentable cell '()' in [1] `collect()` filtering nulls: 1
- unrepresentable cell '()' in [2] OPTIONAL MATCH with previously bound nodes: 1
- unrepresentable cell '()' in [8] Handle aggregation on functions: 1
- unrepresentable cell '({id: 3
- unrepresentable cell '({name: 19
- unrepresentable cell '({numbers: 1
- unrepresentable cell '<(: 13
- unrepresentable cell '<()>' in [15] Variable-length named path: 1
- unrepresentable cell '<()>' in [1] Zero-length named path: 1
- unrepresentable cell '<()>' in [4] Forwarding a path variable: 1
- unrepresentable cell '<({name: 3
- unrepresentable cell '[: 11
- unrepresentable cell '[(: 1
- unrepresentable cell '[()]' in [10] Multiple aggregates on same variable: 1
- unrepresentable cell '[({num: 1
- unrepresentable cell '[<(: 6
- unrepresentable cell '[<({time: 1
- unrepresentable cell '[[: 8
- unrepresentable cell '[[(: 1
- unsupported query: 184

## Failures

- features\clauses_match\Match3.feature :: [30] Fail when using a list or nodes as a node :: FAIL: expected error (a SyntaxError should be raised at compile time: VariableTypeConflict) but outcome was "rows"
- features\clauses_match-where\MatchWhere1.feature :: [14] Fail when filtering path with property predicate :: FAIL: expected error (a SyntaxError should be raised at compile time: InvalidArgumentType) but outcome was "rows"
- features\clauses_match-where\MatchWhere6.feature :: [2] Filter node with false node label predicate after OPTIONAL MATCH :: FAIL: bag mismatch
  expected: ["Null"]
  actual:   []
- features\clauses_return\Return6.feature :: [20] Fail if not returned variables are used inside an expression which contains an aggregation expression :: FAIL: expected error (a SyntaxError should be raised at compile time: AmbiguousAggregationExpression) but outcome was "rows"
- features\clauses_return\Return6.feature :: [21] Fail if more complex expressions, even if returned, are used inside expression which contains an aggregation expression :: FAIL: expected error (a SyntaxError should be raised at compile time: AmbiguousAggregationExpression) but outcome was "rows"
- features\clauses_return-orderby\ReturnOrderBy2.feature :: [13] Fail when sorting on variable removed by DISTINCT :: FAIL: expected error (a SyntaxError should be raised at compile time: UndefinedVariable) but outcome was "rows"
- features\clauses_return-orderby\ReturnOrderBy2.feature :: [14] Fail on aggregation in ORDER BY after RETURN :: FAIL: expected error (a SyntaxError should be raised at compile time: InvalidAggregation) but outcome was "rows"
- features\clauses_return-orderby\ReturnOrderBy6.feature :: [5] Fail if more complex expressions, even if returned, are used inside an order by item which contains an aggregation expression :: FAIL: expected error (a SyntaxError should be raised at compile time: AmbiguousAggregationExpression) but outcome was "rows"
- features\clauses_with-orderBy\WithOrderBy4.feature :: [13] Fail on sorting by a non-projected aggregation on a variable :: FAIL: expected error (a SyntaxError should be raised at compile time: UndefinedVariable) but outcome was "rows"
- features\clauses_with-orderBy\WithOrderBy4.feature :: [14] Fail on sorting by a non-projected aggregation on an expression :: FAIL: expected error (a SyntaxError should be raised at compile time: UndefinedVariable) but outcome was "rows"
- features\expressions_aggregation\Aggregation2.feature :: [5] `max()` over mixed numeric values :: FAIL: bag mismatch
  expected: ["Int(5)"]
  actual:   ["Float(3.2)"]
- features\expressions_aggregation\Aggregation2.feature :: [11] `max()` over mixed values :: FAIL: bag mismatch
  expected: ["Int(1)"]
  actual:   ["Float(0.2)"]
- features\expressions_comparison\Comparison4.feature :: [1] Handling long chains of operators :: FAIL: bag mismatch
  expected: ["[Str(\"B\")]"]
  actual:   ["[Str(\"A\")]", "[Str(\"B\")]", "[Str(\"C\")]"]
- features\expressions_graph\Graph4.feature :: [7] Failing when using `type()` on a node :: FAIL: expected error (a SyntaxError should be raised at compile time: InvalidArgumentType) but outcome was "rows"
- features\expressions_list\List11.feature :: [3] Create an empty list if range direction and step direction are inconsistent :: FAIL: expected result table but outcome was parse error
- features\expressions_list\List12.feature :: [2] Collect and filter using a list comprehension :: FAIL: expected result table but outcome was parse error
- features\expressions_list\List12.feature :: [3] Size of list comprehension :: FAIL: expected result table but outcome was parse error
- features\expressions_list\List6.feature :: [5] Fail for `size()` on paths :: FAIL: expected error (a SyntaxError should be raised at compile time: InvalidArgumentType) but outcome was "rows"
- features\expressions_list\List6.feature :: [8] Get node degree via size of pattern comprehension :: FAIL: expected result table but outcome was parse error
- features\expressions_list\List6.feature :: [9] Get node degree via size of pattern comprehension that specifies a relationship type :: FAIL: expected result table but outcome was parse error
- features\expressions_list\List6.feature :: [10] Get node degree via size of pattern comprehension that specifies multiple relationship types :: FAIL: expected result table but outcome was parse error
- features\expressions_literals\Literals2.feature :: [8] Return the smallest integer :: FAIL: expected result table but outcome was parse error
- features\expressions_literals\Literals3.feature :: [8] Return the smallest hexadecimal integer :: FAIL: expected result table but outcome was parse error
- features\expressions_literals\Literals4.feature :: [8] Return the smallest octal integer :: FAIL: expected result table but outcome was parse error
- features\expressions_literals\Literals6.feature :: [5] Return a single-quoted string with escaped characters :: FAIL: bag mismatch
  expected: ["Str(\"a\\\\\\\\bcn5t'\\\"\\\\\\\\//\\\\\\\\\\\"'\")"]
  actual:   ["Str(\"a\\\\bcn5t'\\\"\\\\//\\\\\\\"'\")"]
- features\expressions_literals\Literals6.feature :: [10] Accept valid Unicode literal :: FAIL: expected result table but outcome was parse error
- features\expressions_path\Path3.feature :: [2] Failing when using `length()` on a node :: FAIL: expected error (a SyntaxError should be raised at compile time: InvalidArgumentType) but outcome was "rows"
- features\expressions_path\Path3.feature :: [3] Failing when using `length()` on a relationship :: FAIL: expected error (a SyntaxError should be raised at compile time: InvalidArgumentType) but outcome was "rows"
- features\expressions_pattern\Pattern1.feature :: [11] Fail on checking self pattern :: FAIL: expected error (a SyntaxError should be raised at compile time: InvalidArgumentType) but outcome was "rows"
- features\expressions_pattern\Pattern2.feature :: [4] Introduce a new node variable in pattern comprehension :: FAIL: expected result table but outcome was parse error
- features\expressions_pattern\Pattern2.feature :: [5] Introduce a new relationship variable in pattern comprehension :: FAIL: expected result table but outcome was parse error
- features\expressions_pattern\Pattern2.feature :: [6] Aggregate on a pattern comprehension :: FAIL: expected result table but outcome was parse error
- features\expressions_precedence\Precedence1.feature :: [11] List predicate takes precedence over comparison operator :: FAIL: bag mismatch
  expected: ["Bool(false)|Bool(false)|Bool(true)"]
  actual:   ["Bool(true)|Bool(false)|Bool(true)"]
- features\expressions_precedence\Precedence4.feature :: [4] String predicate takes precedence over binary boolean operator :: FAIL: expected result table but outcome was exec error
