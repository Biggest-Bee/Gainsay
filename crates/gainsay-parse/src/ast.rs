//! AST for the Gainsay openCypher subset. Expressions carry spans.
#![forbid(unsafe_code)]

use gainsay_graph::Value;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Span {
    pub lo: usize,
    pub hi: usize,
}

impl Span {
    pub fn new(lo: usize, hi: usize) -> Self {
        Self { lo, hi }
    }
}

/// An expression with its source span.
#[derive(Clone, Debug, PartialEq)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
}

impl Expr {
    pub fn new(kind: ExprKind, span: Span) -> Self {
        Self { kind, span }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum ExprKind {
    Lit(Value),
    List(Vec<Expr>),
    Var(String),
    Prop {
        base: Box<Expr>,
        key: String,
    },
    Index {
        base: Box<Expr>,
        idx: Box<Expr>,
    },
    /// Node label predicate: `expr:Label` (openCypher label test expression).
    LabelTest {
        expr: Box<Expr>,
        labels: Vec<String>,
    },
    Unary {
        op: UnOp,
        expr: Box<Expr>,
    },
    Binary {
        op: BinOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    IsNull {
        expr: Box<Expr>,
        negated: bool,
    },
    In {
        expr: Box<Expr>,
        list: Box<Expr>,
        negated: bool,
    },
    StrPred {
        op: StrPredOp,
        expr: Box<Expr>,
        pattern: Box<Expr>,
        negated: bool,
    },
    Case {
        operand: Option<Box<Expr>>,
        whens: Vec<(Expr, Expr)>,
        else_: Option<Box<Expr>>,
    },
    Call {
        name: String,
        distinct: bool,
        args: Vec<Expr>,
        /// true for `count(*)`
        star: bool,
    },
    /// `[x IN list (WHERE pred)? (| body)?]`
    ListComp {
        var: String,
        list: Box<Expr>,
        filter: Option<Box<Expr>>,
        body: Option<Box<Expr>>,
    },
    /// `[(n)-->(m) | expr]` / `[p = (n)-->() | p]`
    PatternComp {
        pattern: Box<Pattern>,
        body: Box<Expr>,
    },
    /// `ALL/ANY/NONE/SINGLE(x IN list (WHERE pred)?)`
    Quantifier {
        op: QuantOp,
        var: String,
        list: Box<Expr>,
        filter: Option<Box<Expr>>,
    },
    /// Existential pattern predicate: `(n)-[]->()` used as a boolean expr.
    /// Inner pattern vars are local; bound outer vars correlate.
    PatternPred {
        pattern: Box<Pattern>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuantOp {
    All,
    Any,
    None,
    Single,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnOp {
    Neg,
    Not,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    Xor,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StrPredOp {
    StartsWith,
    EndsWith,
    Contains,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Query {
    pub clauses: Vec<Clause>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Clause {
    Match(MatchClause),
    With(Projection),
    Return(Projection),
    Unwind(UnwindClause),
}

impl Clause {
    pub fn span(&self) -> Span {
        match self {
            Clause::Match(c) => c.span,
            Clause::With(p) | Clause::Return(p) => p.span,
            Clause::Unwind(u) => u.span,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct MatchClause {
    pub optional: bool,
    pub patterns: Vec<Pattern>,
    pub where_: Option<Expr>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Pattern {
    /// `p = (...)` path variable binding, if present.
    pub path_var: Option<String>,
    /// Alternating node/rel parts, always starting and ending with Node.
    pub parts: Vec<PatternPart>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub enum PatternPart {
    Node(NodePat),
    Rel(RelPat),
}

#[derive(Clone, Debug, PartialEq)]
pub struct NodePat {
    pub var: Option<String>,
    pub labels: Vec<String>,
    /// Inline property map: key -> expr (usually literals).
    pub props: Vec<(String, Expr)>,
    pub span: Span,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir {
    Out,  // -[...]->
    In,   // <-[...]-
    Both, // -[...]-
}

#[derive(Clone, Debug, PartialEq)]
pub struct RelPat {
    pub var: Option<String>,
    pub types: Vec<String>,
    /// `*m..n`: (min, max); `*` = (0, None); `*3` = (3, Some(3)); `*..5` = (0, Some(5))
    pub range: Option<(u64, Option<u64>)>,
    pub props: Vec<(String, Expr)>,
    pub dir: Dir,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Projection {
    pub items: Vec<Expr>,
    /// alias per item (None = keep expr's own name)
    pub aliases: Vec<Option<String>>,
    pub distinct: bool,
    pub where_: Option<Expr>,
    pub order_by: Vec<OrderItem>,
    pub skip: Option<Expr>,
    pub limit: Option<Expr>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub struct OrderItem {
    pub expr: Expr,
    pub desc: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct UnwindClause {
    pub expr: Expr,
    pub var: String,
    pub span: Span,
}
