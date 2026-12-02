//! Pretty-printer: AST -> canonical Cypher text. Round-trip target for tests.
//!
//! Parenthesization rule: compound expressions (Binary, Unary, IsNull, In,
//! StrPred, Case) are wrapped in parens wherever they appear as a child.
//! Parens carry no AST node, so over-parenthesizing is always safe and
//! parse(print(ast)) == ast holds.
#![forbid(unsafe_code)]

use crate::ast::*;

/// Write an identifier, backtick-escaping when not a plain Cypher identifier.
fn write_ident(s: &mut String, name: &str) {
    let plain = {
        let mut chars = name.chars();
        match chars.next() {
            Some(c) if c == '_' || c.is_ascii_alphabetic() => {
                chars.all(|c| c == '_' || c.is_ascii_alphanumeric())
            }
            _ => false,
        }
    };
    if plain {
        s.push_str(name);
        return;
    }
    s.push('`');
    for c in name.chars() {
        match c {
            '`' => s.push_str("\\`"),
            '\\' => s.push_str("\\\\"),
            c => s.push(c),
        }
    }
    s.push('`');
}

/// Render a query as canonical single-line Cypher.
pub fn print_query(q: &Query) -> String {
    let mut s = String::new();
    for (i, c) in q.clauses.iter().enumerate() {
        if i > 0 {
            s.push(' ');
        }
        print_clause(c, &mut s);
    }
    s
}

fn print_clause(c: &Clause, s: &mut String) {
    match c {
        Clause::Match(m) => {
            if m.optional {
                s.push_str("OPTIONAL ");
            }
            s.push_str("MATCH ");
            for (i, p) in m.patterns.iter().enumerate() {
                if i > 0 {
                    s.push_str(", ");
                }
                print_pattern(p, s);
            }
            if let Some(w) = &m.where_ {
                s.push_str(" WHERE ");
                print_expr(w, s);
            }
        }
        Clause::With(p) => {
            s.push_str("WITH ");
            print_projection(p, s);
        }
        Clause::Return(p) => {
            s.push_str("RETURN ");
            print_projection(p, s);
        }
        Clause::Unwind(u) => {
            s.push_str("UNWIND ");
            print_expr(&u.expr, s);
            s.push_str(" AS ");
            write_ident(s, &u.var);
        }
        Clause::Create(c) => {
            s.push_str("CREATE ");
            for (i, p) in c.patterns.iter().enumerate() {
                if i > 0 {
                    s.push_str(", ");
                }
                print_pattern(p, s);
            }
        }
        Clause::Merge(c) => {
            s.push_str("MERGE ");
            for (i, p) in c.patterns.iter().enumerate() {
                if i > 0 {
                    s.push_str(", ");
                }
                print_pattern(p, s);
            }
        }
        Clause::Set(c) => {
            s.push_str("SET ");
            for (i, it) in c.items.iter().enumerate() {
                if i > 0 {
                    s.push_str(", ");
                }
                print_expr(&it.target, s);
                s.push_str(if it.op == SetOp::Set { " = " } else { " += " });
                print_expr(&it.value, s);
            }
        }
        Clause::Delete(c) => {
            if c.detach {
                s.push_str("DETACH ");
            }
            s.push_str("DELETE ");
            for (i, e) in c.exprs.iter().enumerate() {
                if i > 0 {
                    s.push_str(", ");
                }
                print_expr(e, s);
            }
        }
        Clause::Remove(c) => {
            s.push_str("REMOVE ");
            for (i, e) in c.items.iter().enumerate() {
                if i > 0 {
                    s.push_str(", ");
                }
                print_expr(e, s);
            }
        }
        Clause::Foreach(f) => {
            s.push_str("FOREACH ");
            write_ident(s, &f.var);
            s.push_str(" IN ");
            print_expr(&f.list, s);
            s.push_str(" | ");
            for (i, ic) in f.clauses.iter().enumerate() {
                if i > 0 {
                    s.push(' ');
                }
                print_clause(ic, s);
            }
        }
    }
}

fn print_projection(p: &Projection, s: &mut String) {
    if p.distinct {
        s.push_str("DISTINCT ");
    }
    for (i, item) in p.items.iter().enumerate() {
        if i > 0 {
            s.push_str(", ");
        }
        print_expr(item, s);
        if let Some(a) = &p.aliases[i] {
            s.push_str(" AS ");
            write_ident(s, a);
        }
    }
    if let Some(w) = &p.where_ {
        s.push_str(" WHERE ");
        print_expr(w, s);
    }
    if !p.order_by.is_empty() {
        s.push_str(" ORDER BY ");
        for (i, o) in p.order_by.iter().enumerate() {
            if i > 0 {
                s.push_str(", ");
            }
            print_expr(&o.expr, s);
            if o.desc {
                s.push_str(" DESC");
            }
        }
    }
    if let Some(e) = &p.skip {
        s.push_str(" SKIP ");
        print_expr(e, s);
    }
    if let Some(e) = &p.limit {
        s.push_str(" LIMIT ");
        print_expr(e, s);
    }
}

fn print_pattern(p: &Pattern, s: &mut String) {
    if let Some(v) = &p.path_var {
        write_ident(s, v);
        s.push_str(" = ");
    }
    // parts alternate Node, Rel, Node, ... - printing each in order yields
    // `(a)-[r]->(b)-[s]->(c)` because rels carry their own brackets/direction.
    for part in &p.parts {
        match part {
            PatternPart::Node(n) => print_node_pat(n, s),
            PatternPart::Rel(r) => print_rel_pat(r, s),
        }
    }
}

fn print_node_pat(n: &NodePat, s: &mut String) {
    s.push('(');
    if let Some(v) = &n.var {
        write_ident(s, v);
    }
    for l in &n.labels {
        s.push(':');
        write_ident(s, l);
    }
    if !n.props.is_empty() {
        s.push_str(" {");
        for (i, (k, v)) in n.props.iter().enumerate() {
            if i > 0 {
                s.push_str(", ");
            }
            write_ident(s, k);
            s.push_str(": ");
            print_expr(v, s);
        }
        s.push('}');
    }
    s.push(')');
}

fn print_rel_pat(r: &RelPat, s: &mut String) {
    // untyped relationship: -->, --, <--
    let bare = r.var.is_none() && r.types.is_empty() && r.range.is_none() && r.props.is_empty();
    if bare {
        match r.dir {
            Dir::Out => s.push_str("-->"),
            Dir::In => s.push_str("<--"),
            Dir::Both => s.push_str("--"),
        }
        return;
    }
    match r.dir {
        Dir::Out => s.push_str("-["),
        Dir::In => s.push_str("<-["),
        Dir::Both => s.push_str("-["),
    }
    if let Some(v) = &r.var {
        write_ident(s, v);
    }
    if !r.types.is_empty() {
        s.push(':');
        for (i, t) in r.types.iter().enumerate() {
            if i > 0 {
                s.push('|');
            }
            write_ident(s, t);
        }
    }
    if let Some((min, max)) = r.range {
        if !(min == 0 && max.is_none()) {
            s.push('*');
            match max {
                Some(mx) => {
                    s.push_str(&min.to_string());
                    s.push_str("..");
                    s.push_str(&mx.to_string());
                }
                None => {
                    if min > 0 {
                        s.push_str(&min.to_string());
                        s.push_str("..");
                    } else {
                        // (0, None) handled above; unreachable
                    }
                }
            }
        } else {
            s.push('*');
        }
    }
    if !r.props.is_empty() {
        s.push_str(" {");
        for (i, (k, v)) in r.props.iter().enumerate() {
            if i > 0 {
                s.push_str(", ");
            }
            write_ident(s, k);
            s.push_str(": ");
            print_expr(v, s);
        }
        s.push('}');
    }
    s.push(']');
    match r.dir {
        Dir::Out => s.push_str("->"),
        Dir::In | Dir::Both => s.push('-'),
    }
}

/// True if the expr kind is self-delimiting and never needs parens as a child.
fn is_atomic(k: &ExprKind) -> bool {
    matches!(
        k,
        ExprKind::Lit(_)
            | ExprKind::List(_)
            | ExprKind::ListComp { .. }
            | ExprKind::PatternComp { .. }
            | ExprKind::Quantifier { .. }
            | ExprKind::PatternPred { .. }
            | ExprKind::ExistsSub { .. }
            | ExprKind::Param(_)
            | ExprKind::Map(_)
            | ExprKind::Var(_)
            | ExprKind::Call { .. }
            | ExprKind::LabelTest { .. }
            | ExprKind::Prop { .. }
            | ExprKind::Index { .. }
    )
}

/// Print a child expression, parenthesizing compound kinds.
fn print_child(e: &Expr, s: &mut String) {
    if is_atomic(&e.kind) {
        print_expr(e, s);
    } else {
        s.push('(');
        print_expr(e, s);
        s.push(')');
    }
}

/// Print an expr that sits in a "base" position (.prop, [index]). Case and
/// other compound bases need parens; Prop/Index/List/Call/Lit/Var are safe.
fn print_base(e: &Expr, s: &mut String) {
    match &e.kind {
        ExprKind::Lit(_)
        | ExprKind::Var(_)
        | ExprKind::Prop { .. }
        | ExprKind::Index { .. }
        | ExprKind::LabelTest { .. }
        | ExprKind::Call { .. }
        | ExprKind::List(_)
        | ExprKind::ListComp { .. }
        | ExprKind::PatternComp { .. }
        | ExprKind::Quantifier { .. }
        | ExprKind::PatternPred { .. }
        | ExprKind::ExistsSub { .. }
        | ExprKind::Param(_)
        | ExprKind::Map(_) => print_expr(e, s),
        _ => {
            s.push('(');
            print_expr(e, s);
            s.push(')');
        }
    }
}

/// Render a single expression as canonical Cypher text.
pub fn expr_string(e: &Expr) -> String {
    let mut s = String::new();
    print_expr(e, &mut s);
    s
}

fn print_expr(e: &Expr, s: &mut String) {
    match &e.kind {
        ExprKind::Star => s.push('*'),
        ExprKind::Lit(v) => {
            s.push_str(&v.to_literal().unwrap_or_else(|_| "null".into()));
        }
        ExprKind::List(items) => {
            s.push('[');
            for (i, x) in items.iter().enumerate() {
                if i > 0 {
                    s.push_str(", ");
                }
                print_expr(x, s);
            }
            s.push(']');
        }
        ExprKind::Var(v) => write_ident(s, v),
        ExprKind::Prop { base, key } => {
            print_base(base, s);
            s.push('.');
            write_ident(s, key);
        }
        ExprKind::Index { base, idx } => {
            print_base(base, s);
            s.push('[');
            print_expr(idx, s);
            s.push(']');
        }
        ExprKind::Slice { base, lower, upper } => {
            print_base(base, s);
            s.push('[');
            if let Some(l) = lower {
                print_expr(l, s);
            }
            s.push_str("..");
            if let Some(u) = upper {
                print_expr(u, s);
            }
            s.push(']');
        }
        ExprKind::LabelTest { expr, labels } => {
            print_base(expr, s);
            for l in labels {
                s.push(':');
                write_ident(s, l);
            }
        }
        ExprKind::Unary { op, expr } => {
            match op {
                UnOp::Neg => s.push('-'),
                UnOp::Not => s.push_str("NOT "),
            }
            print_child(expr, s);
        }
        ExprKind::Binary { op, left, right } => {
            print_child(left, s);
            s.push(' ');
            s.push_str(match op {
                BinOp::Add => "+",
                BinOp::Sub => "-",
                BinOp::Mul => "*",
                BinOp::Div => "/",
                BinOp::Mod => "%",
                BinOp::Eq => "=",
                BinOp::Ne => "<>",
                BinOp::Lt => "<",
                BinOp::Le => "<=",
                BinOp::Gt => ">",
                BinOp::Ge => ">=",
                BinOp::And => "AND",
                BinOp::Or => "OR",
                BinOp::Xor => "XOR",
                BinOp::Pow => "^",
            });
            s.push(' ');
            print_child(right, s);
        }
        ExprKind::IsNull { expr, negated } => {
            print_child(expr, s);
            s.push_str(if *negated { " IS NOT NULL" } else { " IS NULL" });
        }
        ExprKind::In {
            expr,
            list,
            negated,
        } => {
            print_child(expr, s);
            s.push_str(if *negated { " NOT IN " } else { " IN " });
            print_child(list, s);
        }
        ExprKind::StrPred {
            op,
            expr,
            pattern,
            negated,
        } => {
            print_child(expr, s);
            if *negated {
                s.push_str(" NOT ");
            }
            s.push(' ');
            s.push_str(match op {
                StrPredOp::StartsWith => "STARTS WITH ",
                StrPredOp::EndsWith => "ENDS WITH ",
                StrPredOp::Contains => "CONTAINS ",
                StrPredOp::Regex => " =~ ",
            });
            print_child(pattern, s);
        }
        ExprKind::Case {
            operand,
            whens,
            else_,
        } => {
            s.push_str("CASE ");
            if let Some(o) = operand {
                print_expr(o, s);
                s.push(' ');
            }
            for (cond, res) in whens {
                s.push_str("WHEN ");
                print_expr(cond, s);
                s.push_str(" THEN ");
                print_expr(res, s);
                s.push(' ');
            }
            if let Some(e) = else_ {
                s.push_str("ELSE ");
                print_expr(e, s);
                s.push(' ');
            }
            s.push_str("END");
        }
        ExprKind::Call {
            name,
            distinct,
            args,
            star,
        } => {
            s.push_str(name);
            s.push('(');
            if *distinct {
                s.push_str("DISTINCT ");
            }
            if *star {
                s.push('*');
            } else {
                for (i, a) in args.iter().enumerate() {
                    if i > 0 {
                        s.push_str(", ");
                    }
                    print_expr(a, s);
                }
            }
            s.push(')');
        }
        ExprKind::ListComp {
            var,
            list,
            filter,
            body,
        } => {
            s.push('[');
            write_ident(s, var);
            s.push_str(" IN ");
            print_expr(list, s);
            if let Some(f) = filter {
                s.push_str(" WHERE ");
                print_expr(f, s);
            }
            if let Some(b) = body {
                s.push_str(" | ");
                print_expr(b, s);
            }
            s.push(']');
        }
        ExprKind::PatternComp { pattern, body } => {
            s.push('[');
            print_pattern(pattern, s);
            s.push_str(" | ");
            print_expr(body, s);
            s.push(']');
        }
        ExprKind::Quantifier {
            op,
            var,
            list,
            filter,
        } => {
            s.push_str(match op {
                QuantOp::All => "ALL",
                QuantOp::Any => "ANY",
                QuantOp::None => "NONE",
                QuantOp::Single => "SINGLE",
            });
            s.push('(');
            write_ident(s, var);
            s.push_str(" IN ");
            print_expr(list, s);
            if let Some(f) = filter {
                s.push_str(" WHERE ");
                print_expr(f, s);
            }
            s.push(')');
        }
        ExprKind::PatternPred { pattern } => {
            print_pattern(pattern, s);
        }
        ExprKind::ExistsSub { query } => {
            s.push_str("EXISTS {");
            for (i, c) in query.clauses.iter().enumerate() {
                if i > 0 {
                    s.push(' ');
                }
                print_clause(c, s);
            }
            for u in &query.unions {
                s.push_str(if u.all { " UNION ALL " } else { " UNION " });
                for (i, c) in u.query.clauses.iter().enumerate() {
                    if i > 0 {
                        s.push(' ');
                    }
                    print_clause(c, s);
                }
            }
            s.push_str(" }");
        }
        ExprKind::Param(name) => {
            s.push('$');
            write_ident(s, name);
        }
        ExprKind::Map(entries) => {
            s.push('{');
            for (i, (k, v)) in entries.iter().enumerate() {
                if i > 0 {
                    s.push_str(", ");
                }
                write_ident(s, k);
                s.push_str(": ");
                print_expr(v, s);
            }
            s.push('}');
        }
    }
}
