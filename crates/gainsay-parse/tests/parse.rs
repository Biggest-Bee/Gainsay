use gainsay_parse::{BinOp, Clause, ExprKind, UnOp, parse, print_query};

fn ok(q: &str) -> gainsay_parse::Query {
    parse(q).unwrap_or_else(|e| panic!("parse failed for {q:?}: {e}"))
}

/// Canonical round-trip: parse -> print -> parse -> print must be identical.
/// (Spans legitimately differ when source spacing differs, so we compare the
/// canonical printed form, which is what downstream crates consume.)
fn rt(q: &str) -> String {
    let p1 = ok(q);
    let s1 = print_query(&p1);
    let p2 = ok(&s1);
    let s2 = print_query(&p2);
    assert_eq!(s1, s2, "round-trip mismatch for {q:?}");
    s1
}

#[test]
fn simple_match_return() {
    let s = rt("MATCH (n) RETURN n");
    assert_eq!(s, "MATCH (n) RETURN n");
}

#[test]
fn full_pattern() {
    rt(
        "MATCH (a:Person {name:'x', age: 3})-[r:KNOWS*1..3 {since: 2020}]->(b:Person) RETURN a, b, r",
    );
}

#[test]
fn directions() {
    for q in [
        "MATCH (a)-[:R]->(b) RETURN a",
        "MATCH (a)<-[:R]-(b) RETURN a",
        "MATCH (a)-[:R]-(b) RETURN a",
        "MATCH (a)-[r:R|S*2]->(b) RETURN r",
        "MATCH (a)-->(b) RETURN a",
        "MATCH (a)--(b) RETURN a",
        "MATCH (a)<--(b) RETURN a",
        "MATCH p = (a)-[*1..2]->(b) RETURN nodes(p), relationships(p)",
        "MATCH p = (a)-[:R]->(b)-[:S]->(c) RETURN p",
    ] {
        rt(q);
    }
}

#[test]
fn optional_match_and_where() {
    rt("MATCH (a) OPTIONAL MATCH (a)-[:R]->(b) WHERE b.x > 1 RETURN a, b");
}

#[test]
fn with_clause() {
    rt("MATCH (n) WITH n, count(*) AS c WHERE c > 1 ORDER BY c DESC SKIP 2 LIMIT 10 RETURN n");
}

#[test]
fn unwind() {
    rt("UNWIND [1, 2, 3] AS x RETURN x");
}

#[test]
fn distinct_and_aliases() {
    rt("MATCH (n) RETURN DISTINCT n.name AS name, n.age");
}

#[test]
fn expressions() {
    let cases = [
        "MATCH (n) RETURN n.a + n.b * 2",
        "MATCH (n) RETURN (n.a + n.b) * 2",
        "MATCH (n) RETURN -n.a",
        "MATCH (n) RETURN NOT n.flag",
        "MATCH (n) RETURN n.a = 1 AND n.b <> 2 OR n.c <= 3",
        "MATCH (n) RETURN n.x IS NULL",
        "MATCH (n) RETURN n.x IS NOT NULL",
        "MATCH (n) RETURN n.name IN ['a', 'b']",
        "MATCH (n) RETURN n.name NOT IN ['a']",
        "MATCH (n) RETURN n.name STARTS WITH 'A'",
        "MATCH (n) RETURN n.name ENDS WITH 'z'",
        "MATCH (n) RETURN n.name CONTAINS 'mid'",
        "MATCH (n) RETURN CASE n.a WHEN 1 THEN 'one' ELSE 'other' END",
        "MATCH (n) RETURN CASE WHEN n.a > 1 THEN 'big' WHEN n.a = 1 THEN 'one' END",
        "MATCH (n) RETURN count(*), sum(n.x), avg(n.y), min(n.z), max(n.w), collect(n.id)",
        "MATCH (n) RETURN size(n.tags), coalesce(n.a, 0), toString(n.b), toInteger(n.c), toFloat(n.d)",
        "MATCH (n) RETURN id(n), labels(n), type(r), length(p)",
        "MATCH (n) RETURN n.items[0], n.map['key']",
        "MATCH (n) RETURN [1, 2, n.a]",
    ];
    for q in cases {
        rt(q);
    }
}

#[test]
fn precedence_checks() {
    // NOT binds looser than = : NOT (a = b)
    let q = ok("MATCH (n) RETURN NOT a = b");
    if let Clause::Return(p) = &q.clauses[0] {
        match &p.items[0].kind {
            ExprKind::Unary {
                op: UnOp::Not,
                expr,
            } => assert!(
                matches!(expr.kind, ExprKind::Binary { .. }),
                "expected NOT (a = b)"
            ),
            other => panic!("expected NOT unary, got {other:?}"),
        }
    }

    // IS NULL binds tighter than = : a = (b IS NULL)
    let q = ok("MATCH (n) RETURN a = b IS NULL");
    if let Clause::Return(p) = &q.clauses[0] {
        match &p.items[0].kind {
            ExprKind::Binary { right, .. } => {
                assert!(
                    matches!(right.kind, ExprKind::IsNull { .. }),
                    "expected a = (b IS NULL)"
                );
            }
            other => panic!("expected binary, got {other:?}"),
        }
    }

    // AND binds tighter than OR: a OR (b AND c)
    let q = ok("MATCH (n) RETURN a OR b AND c");
    if let Clause::Return(p) = &q.clauses[0] {
        match &p.items[0].kind {
            ExprKind::Binary {
                op: BinOp::Or,
                right,
                ..
            } => assert!(matches!(
                right.kind,
                ExprKind::Binary { op: BinOp::And, .. }
            )),
            other => panic!("expected OR, got {other:?}"),
        }
    }
}

#[test]
fn unsupported_features() {
    for q in [
        "CREATE (n) RETURN n",
        "MATCH (n) SET n.x = 1 RETURN n",
        "CALL db.labels() YIELD label RETURN label",
        "MATCH (n) RETURN n.name =~ 'A.*'",
        "MATCH (n) RETURN $param",
        "MATCH (n) RETURN exists(n.name)",
        "MATCH (n) RETURN randomUUID()",
        "MATCH (n) RETURN *",
        "MATCH (n) DELETE n",
        "MATCH (n) MERGE (m) RETURN n",
        "MATCH (n) RETURN n.a ^ 2",
    ] {
        let e = parse(q).unwrap_err();
        assert!(
            e.is_unsupported(),
            "{q} should be Unsupported, got {e}"
        );
    }
}

#[test]
fn syntax_errors_no_panic() {
    for q in [
        "",
        "MATCH",
        "MATCH (n)",
        "RETURN",
        "MATCH (n) RETURN",
        "MATCH (n)-[]->(m) RETURN n",
        "MATCH (n {x:}) RETURN n",
        "foo bar baz",
        "MATCH (n) RETURN n.",
        "MATCH (n) RETURN count(",
        "MATCH (n) FROB x",
        "(((",
        "MATCH (n) RETURN n[",
        "\u{0}\u{0}",
        "🎉🎉",
    ] {
        let _ = parse(q); // must not panic
    }
    // These MUST error:
    for q in [
        "",
        "MATCH",
        "MATCH (n)",
        "foo bar baz",
        "MATCH (n) FROB x",
        "🎉🎉",
    ] {
        assert!(parse(q).is_err(), "should fail: {q}");
    }
}

#[test]
fn comments_and_semicolons() {
    rt("// comment\nMATCH (a) /* block */ RETURN a");
    rt("MATCH (a) RETURN a;");
}

#[test]
fn case_insensitive_keywords() {
    rt("match (n) return n.name starts with 'A'");
    rt("MATCH (n) WhErE n.a > 1 ReTuRn n");
}

#[test]
fn backtick_idents() {
    rt("MATCH (`my var`:`odd label`) RETURN `my var`");
    rt("MATCH (n) RETURN n.`weird key`");
}

#[test]
fn prop_access_chain() {
    rt("MATCH (n) RETURN n.a.b.c, (n.x + n.y).z, n.list[0].name");
}

#[test]
fn deep_nesting_is_error_not_crash() {
    // 5000 nested parens / unary minuses must error, not overflow the stack
    let deep_parens = format!("MATCH (n) RETURN {}1{}", "(".repeat(5000), ")".repeat(5000));
    assert!(parse(&deep_parens).is_err());
    let deep_not = format!("MATCH (n) RETURN {}true", "NOT ".repeat(2000));
    assert!(parse(&deep_not).is_err());
    let deep_list = format!("MATCH (n) RETURN {}1{}", "[".repeat(2000), "]".repeat(2000));
    assert!(parse(&deep_list).is_err());
}

#[test]
fn number_formats() {
    rt("MATCH (n) RETURN 1, 1.5, 1e3, -2, 0.5");
}
