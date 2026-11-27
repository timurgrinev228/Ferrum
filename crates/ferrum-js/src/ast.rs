//! JavaScript AST.

#[derive(Clone, Debug)]
pub enum Expr {
    Num(f64),
    BigInt(i128),
    Str(String),
    RegexLit(String, String),
    Bool(bool),
    Null,
    Ident(String),
    This,
    Import(String),
    Decorate { decorator: String, inner: Box<Expr> },
    Array(Vec<Expr>),
    Object(Vec<(String, Expr)>),
    Function { name: Option<String>, params: Vec<String>, body: Vec<Stmt> },
    Arrow { params: Vec<String>, body: ArrowBody },
    Unary { op: String, expr: Box<Expr> },
    Update { op: String, expr: Box<Expr>, prefix: bool },
    Binary { op: String, left: Box<Expr>, right: Box<Expr> },
    Assign { op: String, left: Box<Expr>, right: Box<Expr> },
    Logical { op: String, left: Box<Expr>, right: Box<Expr> },
    Conditional { cond: Box<Expr>, then: Box<Expr>, otherwise: Box<Expr> },
    Call { callee: Box<Expr>, args: Vec<Expr> },
    New { callee: Box<Expr>, args: Vec<Expr> },
    Member { obj: Box<Expr>, prop: String, computed: bool },
    Index { obj: Box<Expr>, index: Box<Expr> },
    OptionalMember { obj: Box<Expr>, prop: String, computed: bool },
    OptionalIndex { obj: Box<Expr>, index: Box<Expr> },
    OptionalCall { callee: Box<Expr>, args: Vec<Expr> },
    Spread(Box<Expr>),
    Yield(Option<Box<Expr>>),
    Generator { name: Option<String>, params: Vec<String>, body: Vec<Stmt> },
    Template(Vec<Expr>),
    Sequence(Vec<Expr>),
}

#[derive(Clone, Debug)]
pub enum ArrowBody { Expr(Box<Expr>), Block(Vec<Stmt>) }

#[derive(Clone, Debug)]
pub enum Pat {
    Ident(String),
    Array(Vec<(Pat, Option<Expr>)>),
    Object(Vec<(String, Pat, Option<Expr>)>),
    Rest(Box<Pat>),
}

#[derive(Clone, Debug)]
pub enum Stmt {
    Expr(Expr),
    Var { kind: String, name: String, init: Option<Expr> },
    VarPat { kind: String, pattern: Pat, init: Option<Expr> },
    Block(Vec<Stmt>),
    If { cond: Expr, then: Box<Stmt>, otherwise: Option<Box<Stmt>> },
    While { cond: Expr, body: Box<Stmt> },
    DoWhile { body: Box<Stmt>, cond: Expr },
    For { init: Option<Box<Stmt>>, cond: Option<Expr>, update: Option<Expr>, body: Box<Stmt> },
    ForIn { name: String, iterable: Expr, body: Box<Stmt> },
    ForOf { name: String, iterable: Expr, body: Box<Stmt> },
    Function { name: String, params: Vec<String>, body: Vec<Stmt> },
    GeneratorFunction { name: String, params: Vec<String>, body: Vec<Stmt> },
    Class { name: String, parent: Option<Expr>, methods: Vec<(String, Expr)>, statics: Vec<(String, Expr)>, private_fields: Vec<(String, Option<Expr>)>, decorators: Vec<String> },
    Switch { expr: Expr, cases: Vec<(Option<Expr>, Vec<Stmt>)> },
    Return(Option<Expr>),
    Break,
    Continue,
    Throw(Expr),
    Try { body: Vec<Stmt>, catch: Option<(String, Vec<Stmt>)>, finally: Vec<Stmt> },
    Import { spec: String, bindings: Vec<(String, String)>, default: Option<String>, namespace: Option<String> },
    Export { decl: Option<Box<Stmt>>, names: Vec<(String, String)>, default: Option<Expr> },
    Empty,
}
