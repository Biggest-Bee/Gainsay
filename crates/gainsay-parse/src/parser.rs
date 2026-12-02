//! Recursive-descent + Pratt parser for the Gainsay Cypher subset.
#![forbid(unsafe_code)]

use crate::ast::*;
use crate::error::ParseError;
use crate::lexer::{Tok, Token, lex};
use gainsay_graph::Value;

/// Parse a complete query. The final clause must be RETURN or WITH.
pub fn parse_query(src: &str) -> Result<Query, ParseError> {
    let toks = lex(src)?;
    let mut p = Parser {
        toks,
        pos: 0,
        depth: 0,
    };
    p.parse_query_body(true)
}

/// Parse a `;`-separated script of statements (graph-setup scripts). Each
/// statement is a clause sequence that need not end in RETURN/WITH.
pub fn parse_script(src: &str) -> Result<Vec<Query>, ParseError> {
    let toks = lex(src)?;
    let mut queries = Vec::new();
    let mut chunk: Vec<Token> = Vec::new();
    for t in toks {
        if matches!(t.tok, Tok::Semi) {
            if !chunk.is_empty() {
                queries.push(parse_chunk(std::mem::take(&mut chunk))?);
            }
        } else {
            chunk.push(t);
        }
    }
    if !chunk.is_empty() {
        queries.push(parse_chunk(chunk)?);
    }
    Ok(queries)
}

fn parse_chunk(toks: Vec<Token>) -> Result<Query, ParseError> {
    let mut p = Parser {
        toks,
        pos: 0,
        depth: 0,
    };
    p.parse_query_body(false)
}

struct Parser {
    toks: Vec<Token>,
    pos: usize,
    /// Recursion depth guard for nested expressions (parens, unary, CASE,
    /// lists, call args). Prevents stack overflow on adversarial input.
    depth: usize,
}

/// Maximum expression nesting depth. Kept low because debug builds use large
/// stack frames; real queries never nest this deep.
const MAX_EXPR_DEPTH: usize = 64;

/// Which write clause a pattern list belongs to.
enum WriteKind {
    Create,
    Merge,
}

/// CREATE/MERGE patterns may not use var-length `*` relationship ranges.
fn reject_varlen(p: &Pattern) -> Result<(), ParseError> {
    for part in &p.parts {
        if let PatternPart::Rel(r) = part
            && r.range.is_some()
        {
            return Err(ParseError::syntax(
                r.span,
                "fixed-length relationship",
                "var-length `*` is not allowed in CREATE/MERGE",
            ));
        }
    }
    Ok(())
}

/// Keywords that cannot be used as bare identifiers.
const RESERVED: &[&str] = &[
    "match", "optional", "where", "return", "with", "unwind", "as", "distinct", "order", "by",
    "skip", "limit", "asc", "desc", "and", "or", "xor", "not", "in", "is", "case", "when", "then",
    "else", "end", "create", "merge", "set", "delete", "remove", "foreach", "call", "yield",
    "union", "all", "using", "load", "csv", "commit", "periodic", "explain", "profile", "require",
];

impl Parser {
    /// Parse one query part: clauses followed by optional UNION continuations.
    /// `require_projection` demands a final RETURN/WITH (queries, not scripts).
    fn parse_query_body(&mut self, require_projection: bool) -> Result<Query, ParseError> {
        let start = self.cur_span();
        let mut clauses = Vec::new();
        let mut unions = Vec::new();
        loop {
            self.skip_semis();
            if self.at_eof() {
                break;
            }
            if self.at_kw("UNION") {
                self.bump();
                let all = self.eat_kw("ALL");
                unions.push(UnionPart {
                    all,
                    query: Box::new(self.parse_query_body(require_projection)?),
                });
                break;
            }
            let clause = self.parse_clause()?;
            clauses.push(clause);
        }
        if clauses.is_empty() {
            return Err(ParseError::empty(start));
        }
        // A query must end with RETURN/WITH (projection) or a write clause
        // (unit result, e.g. `MATCH (n) DELETE n`).
        if require_projection
            && !matches!(
                clauses.last(),
                Some(
                    Clause::Return(_)
                        | Clause::With(_)
                        | Clause::Create(_)
                        | Clause::Merge(_)
                        | Clause::Set(_)
                        | Clause::Delete(_)
                )
            )
        {
            let c = clauses.last().unwrap();
            return Err(ParseError::syntax(
                c.span(),
                "RETURN or WITH as final clause",
                "end of query",
            ));
        }
        let end = self.prev_span();
        Ok(Query {
            clauses,
            unions,
            span: Span::new(start.lo, end.hi),
        })
    }

    // ----- token helpers -----

    fn cur(&self) -> &Tok {
        &self.toks[self.pos.min(self.toks.len() - 1)].tok
    }

    fn cur_span(&self) -> Span {
        self.toks[self.pos.min(self.toks.len() - 1)].span
    }

    fn prev_span(&self) -> Span {
        self.toks[self.pos.saturating_sub(1).min(self.toks.len() - 1)].span
    }

    fn at_eof(&self) -> bool {
        matches!(self.cur(), Tok::Eof)
    }

    fn bump(&mut self) -> Tok {
        let t = self.cur().clone();
        if self.pos < self.toks.len() - 1 {
            self.pos += 1;
        }
        t
    }

    fn at_kw(&self, kw: &str) -> bool {
        matches!(self.cur(), Tok::Ident(s) if s.eq_ignore_ascii_case(kw))
    }

    fn eat_kw(&mut self, kw: &str) -> bool {
        if self.at_kw(kw) {
            self.bump();
            true
        } else {
            false
        }
    }

    fn expect_kw(&mut self, kw: &str) -> Result<(), ParseError> {
        if self.eat_kw(kw) {
            Ok(())
        } else {
            Err(self.expected(kw))
        }
    }

    fn expected(&self, what: impl Into<String>) -> ParseError {
        ParseError::syntax(self.cur_span(), what, self.tok_desc(self.cur()))
    }

    fn tok_desc(&self, t: &Tok) -> String {
        match t {
            Tok::Ident(s) => format!("'{s}'"),
            Tok::BIdent(s) => format!("`{s}`"),
            Tok::Str(s) => format!("'{s}'"),
            Tok::Int(i) => i.to_string(),
            Tok::Float(f) => f.to_string(),
            Tok::Eof => "end of input".into(),
            other => format!("{other:?}"),
        }
    }

    fn expect_tok(&mut self, want: &Tok) -> Result<(), ParseError> {
        if std::mem::discriminant(self.cur()) == std::mem::discriminant(want) {
            self.bump();
            Ok(())
        } else {
            Err(self.expected(format!("{want:?}")))
        }
    }

    /// Consume an identifier (plain or backtick), rejecting reserved words.
    /// True if a `|` appears at bracket-depth 1 before the matching `]`.
    /// Used to detect pattern comprehensions `[(n)-->(m) | e]`.
    fn bracket_has_pipe(&self) -> bool {
        let mut depth = 1usize;
        let mut i = self.pos;
        while i < self.toks.len() {
            match self.toks[i].tok {
                Tok::LBracket => depth += 1,
                Tok::RBracket => {
                    depth -= 1;
                    if depth == 0 {
                        return false;
                    }
                }
                Tok::Pipe if depth == 1 => return true,
                _ => {}
            }
            i += 1;
        }
        false
    }

    fn ident(&mut self) -> Result<String, ParseError> {
        let span = self.cur_span();
        let name = match self.bump() {
            Tok::Ident(s) | Tok::BIdent(s) => s,
            t => return Err(ParseError::syntax(span, "identifier", self.tok_desc(&t))),
        };
        if RESERVED.contains(&name.to_ascii_lowercase().as_str()) {
            return Err(ParseError::syntax(
                span,
                "non-reserved identifier",
                format!("reserved word '{name}'"),
            ));
        }
        Ok(name)
    }

    /// Identifier for positions where keywords are tolerated as names
    /// (labels, rel types, prop keys).
    fn name(&mut self) -> Result<String, ParseError> {
        let span = self.cur_span();
        match self.bump() {
            Tok::Ident(s) | Tok::BIdent(s) | Tok::Str(s) => Ok(s),
            t => Err(ParseError::syntax(span, "name", self.tok_desc(&t))),
        }
    }

    fn skip_semis(&mut self) {
        while matches!(self.cur(), Tok::Semi) {
            self.bump();
        }
    }

    // ----- clauses -----

    fn parse_clause(&mut self) -> Result<Clause, ParseError> {
        let start = self.cur_span();
        // Write/admin clauses: recognized but unsupported.
        for kw in [
            "CALL", "LOAD", "USING", "EXPLAIN", "PROFILE",
        ] {
            if self.at_kw(kw) {
                self.bump();
                return Err(ParseError::unsupported(start, format!("{kw} clause")));
            }
        }
        if self.at_kw("CREATE") {
            self.bump();
            return self.parse_write_patterns(start, WriteKind::Create);
        }
        if self.at_kw("MERGE") {
            self.bump();
            return self.parse_write_patterns(start, WriteKind::Merge);
        }
        if self.at_kw("SET") {
            self.bump();
            return self.parse_set(start);
        }
        if self.at_kw("DETACH") {
            self.bump();
            self.expect_kw("DELETE")?;
            return self.parse_delete(start, true);
        }
        if self.at_kw("DELETE") {
            self.bump();
            return self.parse_delete(start, false);
        }
        if self.at_kw("REMOVE") {
            self.bump();
            return self.parse_remove(start);
        }
        if self.at_kw("FOREACH") {
            self.bump();
            return self.parse_foreach(start);
        }
        if self.eat_kw("OPTIONAL") {
            self.expect_kw("MATCH")?;
            return self.finish_match(true, start);
        }
        if self.at_kw("MATCH") {
            self.bump();
            return self.finish_match(false, start);
        }
        if self.at_kw("WITH") {
            self.bump();
            return self.parse_projection(ClauseKind::With, start);
        }
        if self.at_kw("RETURN") {
            self.bump();
            return self.parse_projection(ClauseKind::Return, start);
        }
        if self.at_kw("UNWIND") {
            self.bump();
            return self.parse_unwind(start);
        }
        Err(self.expected("MATCH, OPTIONAL MATCH, WITH, RETURN or UNWIND"))
    }

    fn finish_match(&mut self, optional: bool, start: Span) -> Result<Clause, ParseError> {
        // MATCH was already consumed (or OPTIONAL MATCH).
        let mut patterns = vec![self.parse_pattern()?];
        while matches!(self.cur(), Tok::Comma) {
            self.bump();
            patterns.push(self.parse_pattern()?);
        }
        let where_ = if self.eat_kw("WHERE") {
            Some(self.parse_expr(0)?)
        } else {
            None
        };
        let end = self.prev_span();
        Ok(Clause::Match(MatchClause {
            optional,
            patterns,
            where_,
            span: Span::new(start.lo, end.hi),
        }))
    }

    fn parse_pattern(&mut self) -> Result<Pattern, ParseError> {
        let start = self.cur_span();
        // optional path variable: `p = (a)-->(b)`
        let path_var = if matches!(self.cur(), Tok::Ident(_) | Tok::BIdent(_))
            && matches!(self.toks.get(self.pos + 1).map(|t| &t.tok), Some(Tok::Eq))
        {
            let v = self.ident()?;
            self.bump(); // =
            Some(v)
        } else {
            None
        };
        let mut parts = vec![PatternPart::Node(self.parse_node_pat()?)];
        loop {
            // leading token: '-' (out/both) or '<-' (in)
            let lead_span = self.cur_span();
            let lead_in = match self.cur() {
                Tok::Dash => {
                    self.bump();
                    false
                }
                Tok::LeftArrow => {
                    self.bump();
                    true
                }
                _ => break,
            };
            if matches!(self.cur(), Tok::LBracket) {
                // typed relationship: [var:Types*range {props}]
                self.bump();
                let rel = self.parse_rel_body()?;
                self.expect_tok(&Tok::RBracket)?;
                let dir = if lead_in {
                    match self.cur() {
                        Tok::Dash => {
                            self.bump();
                            Dir::In
                        }
                        // `<-[r]->`: arrows on both sides = undirected
                        // (TCK Match5 [27]).
                        Tok::Arrow => {
                            self.bump();
                            Dir::Both
                        }
                        _ => return Err(self.expected("'-' or '->'")),
                    }
                } else if matches!(self.cur(), Tok::Arrow) {
                    self.bump();
                    Dir::Out
                } else if matches!(self.cur(), Tok::Dash) {
                    self.bump();
                    Dir::Both
                } else {
                    return Err(self.expected("'->' or '-'"));
                };
                parts.push(PatternPart::Rel(RelPat { dir, ..rel }));
            } else {
                // untyped relationship: -->, --, <--, <-->
                let dir = if lead_in {
                    match self.cur() {
                        Tok::Dash => {
                            self.bump();
                            Dir::In
                        }
                        // `<-->`: LeftArrow + Arrow = bidirectional
                        Tok::Arrow => {
                            self.bump();
                            Dir::Both
                        }
                        _ => return Err(self.expected("'-' or '->'")),
                    }
                } else {
                    match self.cur() {
                        Tok::Arrow => {
                            self.bump();
                            Dir::Out
                        }
                        Tok::Dash => {
                            self.bump();
                            Dir::Both
                        }
                        _ => return Err(self.expected("'->' or '-'")),
                    }
                };
                parts.push(PatternPart::Rel(RelPat {
                    var: None,
                    types: Vec::new(),
                    range: None,
                    props: Vec::new(),
                    dir,
                    span: Span::new(lead_span.lo, self.prev_span().hi),
                }));
            }
            parts.push(PatternPart::Node(self.parse_node_pat()?));
        }
        let end = self.prev_span();
        Ok(Pattern {
            path_var,
            parts,
            span: Span::new(start.lo, end.hi),
        })
    }

    fn parse_node_pat(&mut self) -> Result<NodePat, ParseError> {
        let start = self.cur_span();
        self.expect_tok(&Tok::LParen)?;
        let var = match self.cur() {
            Tok::Ident(_) | Tok::BIdent(_) => Some(self.ident()?),
            _ => None,
        };
        let mut labels = Vec::new();
        while matches!(self.cur(), Tok::Colon) {
            self.bump();
            labels.push(self.name()?);
        }
        let props = if matches!(self.cur(), Tok::LBrace) {
            self.parse_prop_map()?
        } else {
            Vec::new()
        };
        self.expect_tok(&Tok::RParen)?;
        let end = self.prev_span();
        Ok(NodePat {
            var,
            labels,
            props,
            span: Span::new(start.lo, end.hi),
        })
    }

    /// Parse `[ var? :Type(|Type)* range? props? ]` contents (inside brackets).
    fn parse_rel_body(&mut self) -> Result<RelPat, ParseError> {
        let start = self.cur_span();
        let var = match self.cur() {
            Tok::Ident(_) | Tok::BIdent(_) => Some(self.ident()?),
            _ => None,
        };
        let mut types = Vec::new();
        if matches!(self.cur(), Tok::Colon) {
            self.bump();
            types.push(self.name()?);
            while matches!(self.cur(), Tok::Pipe) {
                self.bump();
                // `:A|:B` and `:A|B` forms both allowed
                if matches!(self.cur(), Tok::Colon) {
                    self.bump();
                }
                types.push(self.name()?);
            }
        }
        let range = if matches!(self.cur(), Tok::Star) {
            Some(self.parse_range()?)
        } else {
            None
        };
        let props = if matches!(self.cur(), Tok::LBrace) {
            self.parse_prop_map()?
        } else {
            Vec::new()
        };
        let end = self.prev_span();
        Ok(RelPat {
            var,
            types,
            range,
            props,
            dir: Dir::Out, // patched by caller
            span: Span::new(start.lo, end.hi),
        })
    }

    /// Parse `* [int] ['..' [int]]` after the `*` was peeked (not consumed).
    fn parse_range(&mut self) -> Result<(u64, Option<u64>), ParseError> {
        self.expect_tok(&Tok::Star)?;
        // forms: * | *n | *n..m | *n.. | *..m | *..
        // Per openCypher TCK, an omitted lower bound defaults to 1
        // (`*..0` matches nothing, `*..1` matches only length-1 paths).
        let mut min = 1u64;
        let mut saw_int = false;
        if let Tok::Int(n) = self.cur() {
            if *n < 0 {
                return Err(self.expected("non-negative integer"));
            }
            min = *n as u64;
            saw_int = true;
            self.bump();
        }
        if matches!(self.cur(), Tok::DotDot) {
            self.bump();
            if let Tok::Int(n) = self.cur() {
                if *n < 0 {
                    return Err(self.expected("non-negative integer"));
                }
                let max = *n as u64;
                self.bump();
                // max < min is legal: the range matches nothing (TCK).
                return Ok((min, Some(max)));
            }
            // `*n..` or `*..` : unbounded
            return Ok((min, None));
        }
        if saw_int {
            // `*n` means exactly n
            return Ok((min, Some(min)));
        }
        // bare `*` == `*1..`
        Ok((1, None))
    }

    /// Parse `{ key: expr, ... }` inside a pattern.
    fn parse_prop_map(&mut self) -> Result<Vec<(String, Expr)>, ParseError> {
        self.expect_tok(&Tok::LBrace)?;
        let mut out = Vec::new();
        if matches!(self.cur(), Tok::RBrace) {
            self.bump();
            return Ok(out);
        }
        loop {
            let key = self.name()?;
            self.expect_tok(&Tok::Colon)?;
            let val = self.parse_expr(0)?;
            out.push((key, val));
            match self.cur() {
                Tok::Comma => {
                    self.bump();
                }
                Tok::RBrace => {
                    self.bump();
                    break;
                }
                _ => return Err(self.expected("',' or '}'")),
            }
        }
        Ok(out)
    }

    fn parse_unwind(&mut self, start: Span) -> Result<Clause, ParseError> {
        let expr = self.parse_expr(0)?;
        self.expect_kw("AS")?;
        let var = self.ident()?;
        let end = self.prev_span();
        Ok(Clause::Unwind(UnwindClause {
            expr,
            var,
            span: Span::new(start.lo, end.hi),
        }))
    }

    // ----- write clauses -----

    fn parse_write_patterns(&mut self, start: Span, kind: WriteKind) -> Result<Clause, ParseError> {
        let mut patterns = vec![self.parse_pattern()?];
        reject_varlen(&patterns[0])?;
        while matches!(self.cur(), Tok::Comma) {
            self.bump();
            let p = self.parse_pattern()?;
            reject_varlen(&p)?;
            patterns.push(p);
        }
        let end = self.prev_span();
        let span = Span::new(start.lo, end.hi);
        Ok(match kind {
            WriteKind::Create => Clause::Create(CreateClause { patterns, span }),
            WriteKind::Merge => Clause::Merge(MergeClause { patterns, span }),
        })
    }

    fn parse_set(&mut self, start: Span) -> Result<Clause, ParseError> {
        let mut items = Vec::new();
        loop {
            let ispan = self.cur_span();
            // target: `var` or `var.prop`
            let var = self.ident()?;
            let target = if matches!(self.cur(), Tok::Dot) {
                self.bump();
                let key = self.name()?;
                Expr::new(
                    ExprKind::Prop {
                        base: Box::new(Expr::new(ExprKind::Var(var), ispan)),
                        key,
                    },
                    ispan,
                )
            } else {
                Expr::new(ExprKind::Var(var), ispan)
            };
            let op = if matches!(self.cur(), Tok::Eq) {
                self.bump();
                SetOp::Set
            } else if matches!(self.cur(), Tok::Plus) {
                self.bump();
                self.expect_tok(&Tok::Eq)?;
                SetOp::AddEq
            } else {
                return Err(self.expected("'=' or '+='"));
            };
            let value = self.parse_expr(0)?;
            let iend = self.prev_span();
            items.push(SetItem {
                target,
                op,
                value,
                span: Span::new(ispan.lo, iend.hi),
            });
            if matches!(self.cur(), Tok::Comma) {
                self.bump();
                continue;
            }
            break;
        }
        let end = self.prev_span();
        Ok(Clause::Set(SetClause {
            items,
            span: Span::new(start.lo, end.hi),
        }))
    }

    fn parse_delete(&mut self, start: Span, detach: bool) -> Result<Clause, ParseError> {
        let mut exprs = vec![self.parse_expr(0)?];
        while matches!(self.cur(), Tok::Comma) {
            self.bump();
            exprs.push(self.parse_expr(0)?);
        }
        let end = self.prev_span();
        Ok(Clause::Delete(DeleteClause {
            detach,
            exprs,
            span: Span::new(start.lo, end.hi),
        }))
    }

    /// `REMOVE item [, item]*`; items are `expr.prop` or `expr:Label`,
    /// which the expression grammar already produces as Prop/LabelTest.
    fn parse_remove(&mut self, start: Span) -> Result<Clause, ParseError> {
        let mut items = vec![self.parse_expr(0)?];
        while matches!(self.cur(), Tok::Comma) {
            self.bump();
            items.push(self.parse_expr(0)?);
        }
        // each item must be a property access or label test
        for it in &items {
            if !matches!(
                it.kind,
                ExprKind::Prop { .. } | ExprKind::LabelTest { .. }
            ) {
                return Err(ParseError::syntax(
                    it.span,
                    "REMOVE item",
                    "expected `expr.prop` or `expr:Label`",
                ));
            }
        }
        let end = self.prev_span();
        Ok(Clause::Remove(RemoveClause {
            items,
            span: Span::new(start.lo, end.hi),
        }))
    }

    /// `EXISTS { clause+ }` - subquery clauses run until the closing brace.
    /// The subquery may reference outer variables (correlation).
    fn parse_exists_sub(&mut self, start: Span) -> Result<Expr, ParseError> {
        self.expect_tok(&Tok::LBrace)?;
        let mut clauses = Vec::new();
        let mut unions = Vec::new();
        loop {
            self.skip_semis();
            if matches!(self.cur(), Tok::RBrace) {
                break;
            }
            if self.at_eof() {
                return Err(self.expected("'}'"));
            }
            if self.at_kw("UNION") {
                self.bump();
                let all = self.eat_kw("ALL");
                // union branch: parse clauses until RBrace or next UNION
                let mut sub_clauses = Vec::new();
                let sub_unions = Vec::new();
                loop {
                    self.skip_semis();
                    if matches!(self.cur(), Tok::RBrace) || self.at_kw("UNION") {
                        break;
                    }
                    if self.at_eof() {
                        return Err(self.expected("'}'"));
                    }
                    sub_clauses.push(self.parse_clause()?);
                }
                unions.push(UnionPart {
                    all,
                    query: Box::new(Query {
                        clauses: sub_clauses,
                        unions: sub_unions,
                        span: start,
                    }),
                });
                continue;
            }
            clauses.push(self.parse_clause()?);
        }
        self.expect_tok(&Tok::RBrace)?;
        let end = self.prev_span();
        if clauses.is_empty() && unions.is_empty() {
            return Err(ParseError::syntax(start, "EXISTS subquery", "empty"));
        }
        Ok(Expr::new(
            ExprKind::ExistsSub {
                query: Box::new(Query {
                    clauses,
                    unions,
                    span: Span::new(start.lo, end.hi),
                }),
            },
            Span::new(start.lo, end.hi),
        ))
    }

    /// `FOREACH var IN expr | clause+` - body is restricted to updating
    /// clauses (SET/REMOVE/CREATE/MERGE/DELETE/DETACH DELETE/FOREACH).
    fn parse_foreach(&mut self, start: Span) -> Result<Clause, ParseError> {
        let var = self.ident()?;
        self.expect_kw("IN")?;
        let list = self.parse_expr(0)?;
        self.expect_tok(&Tok::Pipe)?;
        let mut clauses = Vec::new();
        loop {
            let is_write = ["SET", "REMOVE", "CREATE", "MERGE", "DELETE", "DETACH", "FOREACH"]
                .iter()
                .any(|kw| self.at_kw(kw));
            if !is_write {
                break;
            }
            clauses.push(self.parse_clause()?);
        }
        if clauses.is_empty() {
            return Err(ParseError::syntax(
                self.cur_span(),
                "FOREACH body",
                "expected at least one updating clause (SET/REMOVE/CREATE/MERGE/DELETE)",
            ));
        }
        let end = self.prev_span();
        Ok(Clause::Foreach(ForeachClause {
            var,
            list,
            clauses,
            span: Span::new(start.lo, end.hi),
        }))
    }

    // ----- projections -----

    fn parse_projection(&mut self, kind: ClauseKind, start: Span) -> Result<Clause, ParseError> {
        let distinct = self.eat_kw("DISTINCT");
        let mut items = Vec::new();
        let mut aliases = Vec::new();
        loop {
            // `*` expands to all in-scope variables (resolved at exec time)
            if matches!(self.cur(), Tok::Star) {
                self.bump();
                items.push(Expr::new(ExprKind::Star, self.prev_span()));
                aliases.push(None);
                if matches!(self.cur(), Tok::Comma) {
                    self.bump();
                    continue;
                }
                break;
            }
            let expr = self.parse_expr(0)?;
            // optional alias: `AS name` or bare `name` before a clause boundary
            let alias = if self.eat_kw("AS") {
                Some(self.ident()?)
            } else {
                self.bare_alias()
            };
            items.push(expr);
            aliases.push(alias);
            if matches!(self.cur(), Tok::Comma) {
                self.bump();
                continue;
            }
            break;
        }
        // WITH allows WHERE here; RETURN does not.
        let where_ = if kind == ClauseKind::With && self.eat_kw("WHERE") {
            Some(self.parse_expr(0)?)
        } else {
            None
        };
        if kind == ClauseKind::Return && self.at_kw("WHERE") {
            return Err(self.expected("ORDER BY, SKIP, LIMIT or end of RETURN"));
        }
        let mut order_by = Vec::new();
        if self.eat_kw("ORDER") {
            self.expect_kw("BY")?;
            loop {
                let e = self.parse_expr(0)?;
                let desc = if self.eat_kw("DESC") || self.eat_kw("DESCENDING") {
                    true
                } else {
                    let _ = self.eat_kw("ASC") || self.eat_kw("ASCENDING");
                    false
                };
                order_by.push(OrderItem { expr: e, desc });
                if matches!(self.cur(), Tok::Comma) {
                    self.bump();
                    continue;
                }
                break;
            }
        }
        let skip = if self.eat_kw("SKIP") {
            Some(self.parse_expr(0)?)
        } else {
            None
        };
        let limit = if self.eat_kw("LIMIT") {
            Some(self.parse_expr(0)?)
        } else {
            None
        };
        let end = self.prev_span();
        let p = Projection {
            items,
            aliases,
            distinct,
            where_,
            order_by,
            skip,
            limit,
            span: Span::new(start.lo, end.hi),
        };
        Ok(match kind {
            ClauseKind::With => Clause::With(p),
            ClauseKind::Return => Clause::Return(p),
        })
    }

    /// Bare alias: an identifier immediately followed by a clause boundary.
    /// Ambiguous cases (e.g. `RETURN n name WITH ...`) are rejected rather
    /// than guessed - users can always write `AS`.
    fn bare_alias(&mut self) -> Option<String> {
        let is_ident = matches!(self.cur(), Tok::Ident(_) | Tok::BIdent(_));
        if !is_ident {
            return None;
        }
        // Look at the token AFTER the identifier.
        let next_idx = self.pos + 1;
        let next = self.toks.get(next_idx).map(|t| &t.tok).unwrap_or(&Tok::Eof);
        let boundary = matches!(next, Tok::Comma | Tok::Semi | Tok::Eof)
            || matches!(next, Tok::Ident(s) if {
                let l = s.to_ascii_lowercase();
                ["where", "order", "skip", "limit", "with", "return", "match", "unwind"]
                    .contains(&l.as_str())
            });
        if boundary {
            // Check reserved BEFORE consuming: a reserved word here is not an
            // alias (e.g. `RETURN n ORDER BY x` - ORDER is a keyword).
            let reserved = match self.cur() {
                Tok::Ident(s) | Tok::BIdent(s) => {
                    RESERVED.contains(&s.to_ascii_lowercase().as_str())
                }
                _ => false,
            };
            if reserved {
                return None;
            }
            if let Tok::Ident(s) | Tok::BIdent(s) = self.bump() {
                return Some(s);
            }
        }
        None
    }

    // ----- expressions (Pratt) -----

    fn parse_expr(&mut self, min_bp: u8) -> Result<Expr, ParseError> {
        self.depth += 1;
        if self.depth > MAX_EXPR_DEPTH {
            self.depth -= 1;
            return Err(ParseError::syntax(
                self.cur_span(),
                "expression",
                "nesting too deep",
            ));
        }
        let r = self.parse_expr_inner(min_bp);
        self.depth -= 1;
        r
    }

    fn parse_expr_inner(&mut self, min_bp: u8) -> Result<Expr, ParseError> {
        let mut left = self.parse_prefix()?;
        // openCypher chains comparisons: `a < b = c <> d` means
        // `(a < b) AND (b = c) AND (c <> d)`. `chain_right` holds the
        // shared middle operand of the most recent comparison.
        let mut chain_right: Option<Expr> = None;
        loop {
            if matches!(self.cur(), Tok::Dollar) {
                return Err(ParseError::unsupported(self.cur_span(), "$ parameters"));
            }
            // IS [NOT] NULL: binds tighter than comparisons (bp 35), looser
            // than additive (40), so `a = b IS NULL` is `a = (b IS NULL)`.
            if self.at_kw("IS") {
                if 35 < min_bp {
                    break;
                }
                self.bump(); // IS
                let negated = self.eat_kw("NOT");
                if !self.eat_kw("NULL") {
                    return Err(self.expected("NULL after IS [NOT]"));
                }
                let end = self.prev_span();
                let llo = left.span.lo;
                left = Expr::new(
                    ExprKind::IsNull {
                        expr: Box::new(left),
                        negated,
                    },
                    Span::new(llo, end.hi),
                );
                chain_right = None;
                continue;
            }
            // `a NOT IN b`
            if self.at_kw("NOT")
                && matches!(self.toks.get(self.pos + 1).map(|t| &t.tok), Some(Tok::Ident(s)) if s.eq_ignore_ascii_case("in"))
            {
                if 36 < min_bp {
                    break;
                }
                self.bump(); // NOT
                self.bump(); // IN
                let right = self.parse_expr(37)?;
                let end = right.span;
                let llo = left.span.lo;
                left = Expr::new(
                    ExprKind::In {
                        expr: Box::new(left),
                        list: Box::new(right),
                        negated: true,
                    },
                    Span::new(llo, end.hi),
                );
                chain_right = None;
                continue;
            }
            let Some((kind_maker, lbp, rbp)) = self.infix() else {
                break;
            };
            if lbp < min_bp {
                break;
            }
            self.bump();
            // multi-token infix: consume second keyword
            let kind = match kind_maker {
                InfixKind::StrPred(op, _) => {
                    // already consumed first word (STARTS/ENDS); consume WITH or nothing
                    match op {
                        StrPredOp::StartsWith | StrPredOp::EndsWith => {
                            self.expect_kw("WITH")?;
                        }
                        StrPredOp::Contains | StrPredOp::Regex => {}
                    }
                    InfixKind::StrPred(op, false)
                }
                k => k,
            };
            let llo = left.span.lo;
            match kind {
                InfixKind::Bin(op) => {
                    let is_cmp = matches!(
                        op,
                        BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge
                    );
                    if is_cmp && chain_right.is_some() {
                        // chained comparison: `a < b = c` -> `(a < b) AND (b = c)`
                        let prev = chain_right.take().unwrap();
                        let plo = prev.span.lo;
                        let right = self.parse_expr(rbp)?;
                        let end = right.span;
                        let cmp = Expr::new(
                            ExprKind::Binary {
                                op,
                                left: Box::new(prev),
                                right: Box::new(right.clone()),
                            },
                            Span::new(plo, end.hi),
                        );
                        left = Expr::new(
                            ExprKind::Binary {
                                op: BinOp::And,
                                left: Box::new(left),
                                right: Box::new(cmp),
                            },
                            Span::new(llo, end.hi),
                        );
                        chain_right = Some(right);
                        continue;
                    }
                    let right = self.parse_expr(rbp)?;
                    let end = right.span;
                    left = Expr::new(
                        ExprKind::Binary {
                            op,
                            left: Box::new(left),
                            right: Box::new(right.clone()),
                        },
                        Span::new(llo, end.hi),
                    );
                    chain_right = if is_cmp { Some(right) } else { None };
                }
                InfixKind::StrPred(op, negated) => {
                    let right = self.parse_expr(rbp)?;
                    let end = right.span;
                    left = Expr::new(
                        ExprKind::StrPred {
                            op,
                            expr: Box::new(left),
                            pattern: Box::new(right),
                            negated,
                        },
                        Span::new(llo, end.hi),
                    );
                    chain_right = None;
                }
                InfixKind::In(negated) => {
                    let right = self.parse_expr(rbp)?;
                    let end = right.span;
                    left = Expr::new(
                        ExprKind::In {
                            expr: Box::new(left),
                            list: Box::new(right),
                            negated,
                        },
                        Span::new(llo, end.hi),
                    );
                    chain_right = None;
                }
            }
        }
        Ok(left)
    }

    /// Detect an infix operator at the current position.
    /// Returns (kind, left_bp, right_bp).
    fn infix(&self) -> Option<(InfixKind, u8, u8)> {
        match self.cur() {
            Tok::Tilde => Some((InfixKind::StrPred(StrPredOp::Regex, false), 30, 31)),
            Tok::Eq => Some((InfixKind::Bin(BinOp::Eq), 30, 31)),
            Tok::Ne => Some((InfixKind::Bin(BinOp::Ne), 30, 31)),
            Tok::Lt => Some((InfixKind::Bin(BinOp::Lt), 30, 31)),
            Tok::Le => Some((InfixKind::Bin(BinOp::Le), 30, 31)),
            Tok::Gt => Some((InfixKind::Bin(BinOp::Gt), 30, 31)),
            Tok::Ge => Some((InfixKind::Bin(BinOp::Ge), 30, 31)),
            Tok::Plus => Some((InfixKind::Bin(BinOp::Add), 40, 41)),
            Tok::Dash => Some((InfixKind::Bin(BinOp::Sub), 40, 41)),
            Tok::Star => Some((InfixKind::Bin(BinOp::Mul), 50, 51)),
            Tok::Slash => Some((InfixKind::Bin(BinOp::Div), 50, 51)),
            Tok::Percent => Some((InfixKind::Bin(BinOp::Mod), 50, 51)),
            // ^ binds tighter than */%, left-associative, looser than unary minus
            Tok::Caret => Some((InfixKind::Bin(BinOp::Pow), 60, 61)),
            Tok::Ident(s) => {
                let l = s.to_ascii_lowercase();
                match l.as_str() {
                    "and" => Some((InfixKind::Bin(BinOp::And), 20, 21)),
                    "xor" => Some((InfixKind::Bin(BinOp::Xor), 15, 16)),
                    "or" => Some((InfixKind::Bin(BinOp::Or), 10, 11)),
                    "in" => Some((InfixKind::In(false), 36, 37)),
                    "starts" => {
                        if self.next_is_kw("with") {
                            Some((InfixKind::StrPred(StrPredOp::StartsWith, false), 30, 31))
                        } else {
                            None
                        }
                    }
                    "ends" => {
                        if self.next_is_kw("with") {
                            Some((InfixKind::StrPred(StrPredOp::EndsWith, false), 30, 31))
                        } else {
                            None
                        }
                    }
                    "contains" => Some((InfixKind::StrPred(StrPredOp::Contains, false), 30, 31)),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn next_is_kw(&self, kw: &str) -> bool {
        matches!(
            self.toks.get(self.pos + 1).map(|t| &t.tok),
            Some(Tok::Ident(s)) if s.eq_ignore_ascii_case(kw)
        )
    }

    fn parse_prefix(&mut self) -> Result<Expr, ParseError> {
        let span = self.cur_span();
        let mut paren_span = None;
        let kind = match self.cur().clone() {
            Tok::Int(n) => {
                self.bump();
                ExprKind::Lit(Value::Int(n))
            }
            Tok::BigInt(_) => {
                return Err(ParseError::syntax(
                    span,
                    "expression",
                    "integer literal out of range",
                ));
            }
            Tok::Float(f) => {
                self.bump();
                ExprKind::Lit(Value::Float(f))
            }
            Tok::Str(s) => {
                self.bump();
                ExprKind::Lit(Value::Str(s))
            }
            Tok::Ident(s) => {
                let l = s.to_ascii_lowercase();
                match l.as_str() {
                    "true" => {
                        self.bump();
                        ExprKind::Lit(Value::Bool(true))
                    }
                    "false" => {
                        self.bump();
                        ExprKind::Lit(Value::Bool(false))
                    }
                    "null" => {
                        self.bump();
                        ExprKind::Lit(Value::Null)
                    }
                    "not" => {
                        self.bump();
                        let operand = self.parse_expr(25)?;
                        let end = operand.span;
                        return Ok(Expr::new(
                            ExprKind::Unary {
                                op: UnOp::Not,
                                expr: Box::new(operand),
                            },
                            Span::new(span.lo, end.hi),
                        ));
                    }
                    "case" => return self.parse_case(span),
                    "exists" => {
                        self.bump();
                        if matches!(self.cur(), Tok::LBrace) {
                            // EXISTS { subquery }
                            return self.parse_exists_sub(span);
                        }
                        // deprecated exists(pattern) / exists(expr): parse the
                        // parenthesized argument; a pattern predicate already
                        // means "does this pattern match".
                        if !matches!(self.cur(), Tok::LParen) {
                            return Err(self.expected("'{' or '(' after exists"));
                        }
                        self.bump();
                        let inner = self.parse_expr(0)?;
                        self.expect_tok(&Tok::RParen)?;
                        let end = self.prev_span();
                        // exists(n.prop) is the deprecated property-existence
                        // form: true iff the property is present (not null).
                        let kind = match inner.kind {
                            ExprKind::Prop { .. } => ExprKind::IsNull {
                                expr: Box::new(Expr::new(inner.kind, inner.span)),
                                negated: true,
                            },
                            k => k,
                        };
                        return Ok(Expr::new(kind, Span::new(span.lo, end.hi)));
                    }
                    _ => {
                        let is_quantifier = matches!(
                            l.to_ascii_lowercase().as_str(),
                            "any" | "none" | "single" | "all"
                        );
                        if RESERVED.contains(&l.as_str()) && !is_quantifier {
                            return Err(ParseError::syntax(
                                span,
                                "expression",
                                format!("reserved word '{s}'"),
                            ));
                        }
                        self.bump();
                        // function call?
                        if matches!(self.cur(), Tok::LParen) {
                            if is_quantifier {
                                self.parse_quantifier(span, &l)?
                            } else {
                                self.parse_call(s)?
                            }
                        } else if is_quantifier {
                            return Err(ParseError::syntax(
                                span,
                                "expression",
                                format!("reserved word '{s}'"),
                            ));
                        } else if matches!(
                            l.to_ascii_lowercase().as_str(),
                            "date"
                                | "time"
                                | "datetime"
                                | "localtime"
                                | "localdatetime"
                                | "duration"
                        ) && matches!(self.cur(), Tok::Str(_))
                        {
                            // ident already bumped above
                            let s = match self.bump() {
                                Tok::Str(s) => s,
                                _ => unreachable!(),
                            };
                            match gainsay_graph::parse_temporal_literal(&l, &s) {
                                Ok(t) => ExprKind::Lit(Value::Temporal(t)),
                                Err(msg) => {
                                    return Err(ParseError::syntax(
                                        span,
                                        "temporal literal",
                                        msg,
                                    ))
                                }
                            }
                        } else {
                            ExprKind::Var(s)
                        }
                    }
                }
            }
            Tok::BIdent(s) => {
                self.bump();
                ExprKind::Var(s)
            }
            Tok::LBrace => {
                // map literal `{key: expr, ...}`; keys are idents or strings
                self.bump();
                let mut entries = Vec::new();
                if !matches!(self.cur(), Tok::RBrace) {
                    loop {
                        let key = match self.cur() {
                            Tok::Ident(s) | Tok::BIdent(s) => {
                                let k = s.clone();
                                self.bump();
                                k
                            }
                            Tok::Str(s) => {
                                let k = s.clone();
                                self.bump();
                                k
                            }
                            _ => return Err(self.expected("map key")),
                        };
                        self.expect_tok(&Tok::Colon)?;
                        let v = self.parse_expr(0)?;
                        entries.push((key, v));
                        match self.cur() {
                            Tok::Comma => {
                                self.bump();
                            }
                            Tok::RBrace => break,
                            _ => return Err(self.expected("',' or '}'")),
                        }
                    }
                }
                self.expect_tok(&Tok::RBrace)?;
                ExprKind::Map(entries)
            }
            Tok::LBracket => {
                self.bump();
                // list comprehension: `[x IN list (WHERE pred)? (| body)?]`
                if matches!(self.cur(), Tok::Ident(_) | Tok::BIdent(_))
                    && matches!(
                        self.toks.get(self.pos + 1).map(|t| &t.tok),
                        Some(Tok::Ident(s)) if s.eq_ignore_ascii_case("in")
                    )
                {
                    let var = self.ident()?;
                    self.bump(); // IN
                    let list = self.parse_expr(0)?;
                    let filter = if self.at_kw("WHERE") {
                        self.bump();
                        Some(Box::new(self.parse_expr(0)?))
                    } else {
                        None
                    };
                    let body = if matches!(self.cur(), Tok::Pipe) {
                        self.bump();
                        Some(Box::new(self.parse_expr(0)?))
                    } else {
                        None
                    };
                    self.expect_tok(&Tok::RBracket)?;
                    return Ok(Expr::new(
                        ExprKind::ListComp {
                            var,
                            list: Box::new(list),
                            filter,
                            body,
                        },
                        Span::new(span.lo, self.prev_span().hi),
                    ));
                }
                // pattern comprehension: `[(n)-->(m) | e]` / `[p = ... | e]`
                // recognized by a top-level `|` before the closing `]`.
                if self.bracket_has_pipe() {
                    let pattern = self.parse_pattern()?;
                    if !matches!(self.cur(), Tok::Pipe) {
                        return Err(self.expected("'|'"));
                    }
                    self.bump();
                    let body = self.parse_expr(0)?;
                    self.expect_tok(&Tok::RBracket)?;
                    return Ok(Expr::new(
                        ExprKind::PatternComp {
                            pattern: Box::new(pattern),
                            body: Box::new(body),
                        },
                        Span::new(span.lo, self.prev_span().hi),
                    ));
                }
                let mut items = Vec::new();
                if !matches!(self.cur(), Tok::RBracket) {
                    loop {
                        items.push(self.parse_expr(0)?);
                        match self.cur() {
                            Tok::Comma => {
                                self.bump();
                            }
                            Tok::RBracket => break,
                            _ => return Err(self.expected("',' or ']'")),
                        }
                    }
                }
                self.expect_tok(&Tok::RBracket)?;
                ExprKind::List(items)
            }
            Tok::LParen => {
                // Pattern predicate `(n)-[]->()` used as a boolean expression.
                // Speculatively parse a pattern; only accept when it has at
                // least one relationship (a lone `(n)` is a parenthesized
                // expression, not a predicate).
                let save = self.pos;
                match self.parse_pattern() {
                    Ok(pat) if pat.parts.len() >= 3 && pat.path_var.is_none() => {
                        ExprKind::PatternPred {
                            pattern: Box::new(pat),
                        }
                    }
                    _ => {
                        self.pos = save;
                        self.bump();
                        let e = self.parse_expr(0)?;
                        self.expect_tok(&Tok::RParen)?;
                        paren_span = Some(Span::new(span.lo, self.prev_span().hi));
                        e.kind // fall through to postfix (.prop, [index])
                    }
                }
            }
            Tok::Dash => {
                self.bump();
                // `-9223372036854775808`: the magnitude overflows i64 but
                // negated it is exactly i64::MIN.
                if let Tok::BigInt(v) = self.cur() {
                    let v = *v;
                    self.bump();
                    let neg = v
                        .checked_neg()
                        .and_then(|n| i64::try_from(n).ok())
                        .ok_or_else(|| {
                            ParseError::syntax(span, "expression", "integer literal out of range")
                        })?;
                    return Ok(Expr::new(
                        ExprKind::Lit(Value::Int(neg)),
                        Span::new(span.lo, self.prev_span().hi),
                    ));
                }
                // unary minus binds tighter than ^ (TCK Precedence2 [4]):
                // `-3 ^ 2` is `(-3) ^ 2`, so the operand excludes ^.
                let operand = self.parse_expr(61)?;
                let end = operand.span;
                return Ok(Expr::new(
                    ExprKind::Unary {
                        op: UnOp::Neg,
                        expr: Box::new(operand),
                    },
                    Span::new(span.lo, end.hi),
                ));
            }
            Tok::Dollar => {
                // `$name` or `$1` parameter reference
                self.bump();
                let name = match self.cur() {
                    Tok::Ident(s) | Tok::BIdent(s) => {
                        let n = s.clone();
                        self.bump();
                        n
                    }
                    Tok::Int(n) => {
                        let n = n.to_string();
                        self.bump();
                        n
                    }
                    _ => return Err(self.expected("parameter name")),
                };
                ExprKind::Param(name)
            }
            t => return Err(ParseError::syntax(span, "expression", self.tok_desc(&t))),
        };
        // postfix: .prop and [index]
        let mut expr = Expr::new(kind, paren_span.unwrap_or(span));
        loop {
            match self.cur() {
                Tok::Dot => {
                    self.bump();
                    let key = self.name()?;
                    let end = self.prev_span();
                    expr = Expr::new(
                        ExprKind::Prop {
                            base: Box::new(expr.clone()),
                            key,
                        },
                        Span::new(expr.span.lo, end.hi),
                    );
                }
                Tok::LBracket => {
                    self.bump();
                    // slice `base[lo..hi]` vs index `base[i]`
                    let mut lower = None;
                    if matches!(self.cur(), Tok::DotDot) {
                        self.bump(); // consume `..`
                    } else {
                        let e = self.parse_expr(0)?;
                        if matches!(self.cur(), Tok::DotDot) {
                            lower = Some(e);
                            self.bump(); // consume `..`
                        } else {
                            self.expect_tok(&Tok::RBracket)?;
                            let end = self.prev_span();
                            expr = Expr::new(
                                ExprKind::Index {
                                    base: Box::new(expr.clone()),
                                    idx: Box::new(e),
                                },
                                Span::new(expr.span.lo, end.hi),
                            );
                            continue;
                        }
                    }
                    let upper = if matches!(self.cur(), Tok::RBracket) {
                        None
                    } else {
                        Some(Box::new(self.parse_expr(0)?))
                    };
                    self.expect_tok(&Tok::RBracket)?;
                    let end = self.prev_span();
                    expr = Expr::new(
                        ExprKind::Slice {
                            base: Box::new(expr.clone()),
                            lower: lower.map(Box::new),
                            upper,
                        },
                        Span::new(expr.span.lo, end.hi),
                    );
                }
                Tok::LBrace => {
                    // map projection: `expr { .* | item [, item]* }`
                    // desugared to a call to a hidden builtin so no new
                    // ExprKind variant is needed.
                    self.bump();
                    let base = expr.clone();
                    let mut args = vec![base];
                    // optional `.*` item (Dot then Star)
                    if matches!(self.cur(), Tok::Dot) {
                        self.bump();
                        self.expect_tok(&Tok::Star)?;
                        args.push(map_proj_item(true, None, Expr::new(
                            ExprKind::Lit(Value::Bool(true)),
                            self.prev_span(),
                        )));
                        if matches!(self.cur(), Tok::Comma) {
                            self.bump();
                        }
                    }
                    while !matches!(self.cur(), Tok::RBrace) {
                        let mut item = self.parse_expr(0)?;
                        // bare `name` inside a projection means `base.name`
                        if let ExprKind::Var(v) = &item.kind {
                            let key = v.clone();
                            item = Expr::new(
                                ExprKind::Prop {
                                    base: Box::new(args[0].clone()),
                                    key,
                                },
                                item.span,
                            );
                        }
                        let alias = if self.eat_kw("AS") {
                            Some(self.name()?)
                        } else {
                            None
                        };
                        // derive key: alias, else Prop key
                        let key = alias.clone().or_else(|| match &item.kind {
                            ExprKind::Prop { key, .. } => Some(key.clone()),
                            _ => None,
                        });
                        let Some(key) = key else {
                            return Err(ParseError::syntax(
                                item.span,
                                "map projection entry",
                                "non-property entry requires AS alias",
                            ));
                        };
                        args.push(map_proj_item(false, Some(key), item));
                        if matches!(self.cur(), Tok::Comma) {
                            self.bump();
                        } else {
                            break;
                        }
                    }
                    self.expect_tok(&Tok::RBrace)?;
                    let end = self.prev_span();
                    expr = Expr::new(
                        ExprKind::Call {
                            name: MAP_PROJ_FN.to_string(),
                            distinct: false,
                            args,
                            star: false,
                        },
                        Span::new(expr.span.lo, end.hi),
                    );
                }
                Tok::Colon => {
                    // label predicate: expr:Label[:Label2...]
                    self.bump();
                    let mut labels = vec![self.name()?];
                    while matches!(self.cur(), Tok::Colon) {
                        self.bump();
                        labels.push(self.name()?);
                    }
                    let end = self.prev_span();
                    expr = Expr::new(
                        ExprKind::LabelTest {
                            expr: Box::new(expr.clone()),
                            labels,
                        },
                        Span::new(expr.span.lo, end.hi),
                    );
                }
                _ => break,
            }
        }
        // fix span: expr.span was `span` (start only) - rebuild hi from last token
        let hi = self.prev_span().hi;
        if expr.span.hi == span.hi && hi > span.hi {
            expr.span.hi = hi;
        }
        Ok(expr)
    }

    fn parse_call(&mut self, name: String) -> Result<ExprKind, ParseError> {
        // cur is '('
        let call_span = self.cur_span();
        self.bump(); // (
        let distinct = self.eat_kw("DISTINCT");
        let mut args = Vec::new();
        let mut star = false;
        if matches!(self.cur(), Tok::Star) {
            self.bump();
            star = true;
        } else if !matches!(self.cur(), Tok::RParen) {
            loop {
                args.push(self.parse_expr(0)?);
                match self.cur() {
                    Tok::Comma => {
                        self.bump();
                    }
                    Tok::RParen => break,
                    _ => return Err(self.expected("',' or ')'")),
                }
            }
        }
        self.expect_tok(&Tok::RParen)?;
        let lname = name.to_ascii_lowercase();
        const FUNCS: &[&str] = &[
            "count",
            "sum",
            "avg",
            "min",
            "max",
            "collect",
            "size",
            "coalesce",
            "tointeger",
            "tofloat",
            "tostring",
            "id",
            "labels",
            "type",
            "length",
            "nodes",
            "relationships",
            "abs",
            "sqrt",
            "ceil",
            "floor",
            "round",
            "sign",
            "exp",
            "log",
            "log10",
            "sin",
            "cos",
            "tan",
            "asin",
            "acos",
            "atan",
            "atan2",
            "sinh",
            "cosh",
            "tanh",
            "degrees",
            "radians",
            "pi",
            "e",
            "rand",
            "range",
            "head",
            "tail",
            "last",
            "keys",
            "values",
            "properties",
            "reverse",
            "tolower",
            "toupper",
            "substring",
            "split",
            "replace",
            "trim",
            "ltrim",
            "rtrim",
            "left",
            "right",
            "percentilecont",
            "percentiledisc",
            "stdev",
            "stdevp",
            "date",
            "time",
            "datetime",
            "localtime",
            "localdatetime",
            "duration",
            "timestamp",
            "randomuuid",
            "point",
            "distance",
        ];
        if !FUNCS.contains(&lname.as_str()) {
            // Valid openCypher functions we haven't implemented stay
            // Unsupported (honest skip); anything else is UnknownFunction.
            const KNOWN_UNSUPPORTED: &[&str] = &["char_length", "character_length"];
            if KNOWN_UNSUPPORTED.contains(&lname.as_str()) {
                return Err(ParseError::unsupported(
                    call_span,
                    format!("function {name}()"),
                ));
            }
            return Err(ParseError::syntax(
                call_span,
                "function call",
                format!("unknown function {name}()"),
            ));
        }
        if star && lname != "count" {
            return Err(ParseError::unsupported(call_span, "star argument"));
        }
        if distinct && !["count", "sum", "avg", "min", "max", "collect"].contains(&lname.as_str()) {
            return Err(ParseError::unsupported(
                call_span,
                format!("DISTINCT in {name}()"),
            ));
        }
        Ok(ExprKind::Call {
            name: lname,
            distinct,
            args,
            star,
        })
    }

    /// `ALL(x IN list WHERE pred)` and friends. `name` already consumed;
    /// cur is `(`.
    fn parse_quantifier(&mut self, span: Span, name: &str) -> Result<ExprKind, ParseError> {
        let op = match name.to_ascii_lowercase().as_str() {
            "all" => QuantOp::All,
            "any" => QuantOp::Any,
            "none" => QuantOp::None,
            "single" => QuantOp::Single,
            _ => unreachable!(),
        };
        self.bump(); // (
        let var = self.ident()?;
        self.expect_kw("IN")?;
        let list = self.parse_expr(0)?;
        let filter = if self.at_kw("WHERE") {
            self.bump();
            Some(Box::new(self.parse_expr(0)?))
        } else {
            None
        };
        self.expect_tok(&Tok::RParen)?;
        let _ = span;
        Ok(ExprKind::Quantifier {
            op,
            var,
            list: Box::new(list),
            filter,
        })
    }

    fn parse_case(&mut self, start: Span) -> Result<Expr, ParseError> {
        self.bump(); // CASE
        let operand = if self.at_kw("WHEN") {
            None
        } else {
            Some(Box::new(self.parse_expr(0)?))
        };
        let mut whens = Vec::new();
        while self.eat_kw("WHEN") {
            let cond = self.parse_expr(0)?;
            self.expect_kw("THEN")?;
            let res = self.parse_expr(0)?;
            whens.push((cond, res));
        }
        if whens.is_empty() {
            return Err(self.expected("WHEN"));
        }
        let else_ = if self.eat_kw("ELSE") {
            Some(Box::new(self.parse_expr(0)?))
        } else {
            None
        };
        self.expect_kw("END")?;
        let end = self.prev_span();
        Ok(Expr::new(
            ExprKind::Case {
                operand,
                whens,
                else_,
            },
            Span::new(start.lo, end.hi),
        ))
    }
}

/// Build one map-projection item argument: a `{k: ..., e: ...}` map literal.
/// `k` is Null for the `.*` star item, else the output key string.
fn map_proj_item(star: bool, key: Option<String>, expr: Expr) -> Expr {
    let span = expr.span;
    let kv = if star {
        Expr::new(ExprKind::Lit(Value::Null), span)
    } else {
        Expr::new(
            ExprKind::Lit(Value::Str(key.unwrap_or_default())),
            span,
        )
    };
    let mut entries = vec![("k".to_string(), kv)];
    if !star {
        entries.push(("e".to_string(), expr));
    }
    Expr::new(ExprKind::Map(entries), span)
}

#[derive(Clone, Copy, PartialEq)]
enum ClauseKind {
    With,
    Return,
}

enum InfixKind {
    Bin(BinOp),
    StrPred(StrPredOp, bool),
    In(bool),
}
