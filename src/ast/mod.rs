use std::fmt;

use crate::diagnostics::Span;

/// Explicit Nova type annotation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypeExpr {
    Ig,
    F,
    B,
    S,
    C,
    Big,
    Cx,
    Void,
    List(Box<TypeExpr>),
    Set(Box<TypeExpr>),
    Map(Box<TypeExpr>, Box<TypeExpr>),
    Channel(Box<TypeExpr>),
    Generic { name: String, args: Vec<TypeExpr> },
    Custom(String),
    Optional(Box<TypeExpr>),
    Tuple(Vec<TypeExpr>),
}

impl TypeExpr {
    pub fn is_optional(&self) -> bool {
        matches!(self, TypeExpr::Optional(_))
    }

    pub fn is_numeric(&self) -> bool {
        matches!(
            self,
            TypeExpr::Ig | TypeExpr::F | TypeExpr::Big | TypeExpr::Cx
        )
    }

    /// Recursively substitute generic type parameters using `map`.
    pub fn substitute(&self, map: &std::collections::HashMap<String, TypeExpr>) -> TypeExpr {
        if map.is_empty() {
            return self.clone();
        }
        match self {
            TypeExpr::Custom(name) => map.get(name).cloned().unwrap_or_else(|| self.clone()),
            TypeExpr::List(inner) => TypeExpr::List(Box::new(inner.substitute(map))),
            TypeExpr::Set(inner) => TypeExpr::Set(Box::new(inner.substitute(map))),
            TypeExpr::Map(k, v) => {
                TypeExpr::Map(Box::new(k.substitute(map)), Box::new(v.substitute(map)))
            }
            TypeExpr::Channel(inner) => TypeExpr::Channel(Box::new(inner.substitute(map))),
            TypeExpr::Generic { name, args } => {
                let resolved_name = map.get(name).and_then(|t| match t {
                    TypeExpr::Custom(n) => Some(n.clone()),
                    _ => None,
                });
                TypeExpr::Generic {
                    name: resolved_name.unwrap_or_else(|| name.clone()),
                    args: args.iter().map(|a| a.substitute(map)).collect(),
                }
            }
            TypeExpr::Optional(inner) => TypeExpr::Optional(Box::new(inner.substitute(map))),
            TypeExpr::Tuple(elems) => {
                TypeExpr::Tuple(elems.iter().map(|e| e.substitute(map)).collect())
            }
            other => other.clone(),
        }
    }
}

impl fmt::Display for TypeExpr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TypeExpr::Ig => write!(f, "ig"),
            TypeExpr::F => write!(f, "f"),
            TypeExpr::B => write!(f, "b"),
            TypeExpr::S => write!(f, "s"),
            TypeExpr::C => write!(f, "c"),
            TypeExpr::Big => write!(f, "big"),
            TypeExpr::Cx => write!(f, "cx"),
            TypeExpr::Void => write!(f, "void"),
            TypeExpr::List(inner) => write!(f, "list[{}]", inner),
            TypeExpr::Set(inner) => write!(f, "set[{}]", inner),
            TypeExpr::Map(k, v) => write!(f, "map[{}, {}]", k, v),
            TypeExpr::Channel(inner) => write!(f, "Channel[{}]", inner),
            TypeExpr::Generic { name, args } => {
                let parts: Vec<String> = args.iter().map(|t| t.to_string()).collect();
                write!(f, "{}[{}]", name, parts.join(", "))
            }
            TypeExpr::Custom(name) => write!(f, "{}", name),
            TypeExpr::Optional(inner) => write!(f, "{}?", inner),
            TypeExpr::Tuple(elems) => {
                let parts: Vec<String> = elems.iter().map(|t| t.to_string()).collect();
                write!(f, "({})", parts.join(", "))
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Program {
    pub statements: Vec<Stmt>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Stmt {
    pub kind: StmtKind,
    pub span: Span,
}

impl Stmt {
    pub fn new(kind: StmtKind, span: Span) -> Self {
        Self { kind, span }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum AugOp {
    Add,
    Sub,
    Mul,
    Div,
    FloorDiv,
    Mod,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Param {
    pub name: String,
    pub type_ann: Option<TypeExpr>,
    pub default: Option<Expr>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum DestructPattern {
    Ident(String),
    Tuple(Vec<DestructPattern>),
    List(Vec<DestructPattern>),
    Rest(Option<String>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum MatchPattern {
    Int(i64),
    Float(f64),
    Bool(bool),
    Str(String),
    Null,
    Wildcard,
    Binding(String),
    Or(Vec<MatchPattern>),
    Range {
        start: i64,
        end: i64,
        inclusive: bool,
    },
    Tuple(Vec<MatchPattern>),
    List(Vec<MatchPattern>),
    Rest(Option<String>),
    Enum {
        enum_name: Option<String>,
        variant: String,
        args: Vec<MatchPattern>,
    },
    TypePattern {
        binding: Option<String>,
        ty: TypeExpr,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct EnumVariantDef {
    pub name: String,
    pub fields: Vec<(Option<String>, Option<TypeExpr>)>,
    pub value: Option<Expr>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HandleClause {
    pub error_type: Option<String>,
    pub binding: Option<String>,
    pub body: Vec<Stmt>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ImportItem {
    Module {
        path: Vec<String>,
        alias: Option<String>,
    },
    From {
        path: Vec<String>,
        names: Vec<(String, Option<String>)>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Visibility {
    #[default]
    Public,
    Private,
    Protected,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Decorator {
    StaticMethod,
    ClassMethod,
    Property,
    Setter,
    Abstract,
    Custom(Expr),
}

#[derive(Debug, Clone, PartialEq)]
pub struct InterfaceMethodSig {
    pub name: String,
    pub params: Vec<Param>,
    pub return_type: Option<TypeExpr>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum StmtKind {
    Assign {
        name: String,
        is_const: bool,
        type_ann: Option<TypeExpr>,
        visibility: Visibility,
        value: Expr,
    },
    TupleUnpack {
        names: Vec<String>,
        value: Expr,
    },
    DestructAssign {
        pattern: DestructPattern,
        is_const: bool,
        value: Expr,
    },
    IndexAssign {
        target: Expr,
        index: Expr,
        value: Expr,
    },
    FieldAssign {
        target: Expr,
        field: String,
        visibility: Option<Visibility>,
        type_ann: Option<TypeExpr>,
        value: Expr,
    },
    AugAssign {
        name: String,
        op: AugOp,
        value: Expr,
    },
    If {
        branches: Vec<(Expr, Vec<Stmt>)>,
        else_body: Option<Vec<Stmt>>,
    },
    Check {
        branches: Vec<(Expr, Vec<Stmt>)>,
        else_body: Option<Vec<Stmt>>,
    },
    Match {
        subject: Expr,
        arms: Vec<(MatchPattern, Option<Expr>, Span, Vec<Stmt>)>,
    },
    While {
        cond: Expr,
        body: Vec<Stmt>,
    },
    For {
        var: String,
        var_pattern: Option<DestructPattern>,
        iter: Expr,
        filter: Option<Expr>,
        body: Vec<Stmt>,
    },
    ParallelFor {
        var: String,
        iter: Expr,
        filter: Option<Expr>,
        body: Vec<Stmt>,
    },
    FnDecl {
        name: String,
        type_params: Vec<String>,
        params: Vec<Param>,
        return_type: Option<TypeExpr>,
        body: Vec<Stmt>,
        is_async: bool,
        visibility: Visibility,
        is_final: bool,
        decorators: Vec<Decorator>,
    },
    ClassDecl {
        name: String,
        type_params: Vec<String>,
        parent: Option<String>,
        parent_type_args: Vec<TypeExpr>,
        interfaces: Vec<String>,
        is_abstract: bool,
        is_final: bool,
        is_frozen: bool,
        decorators: Vec<Decorator>,
        body: Vec<Stmt>,
    },
    EnumDecl {
        name: String,
        type_params: Vec<String>,
        variants: Vec<EnumVariantDef>,
        methods: Vec<Stmt>,
    },
    InterfaceDecl {
        name: String,
        type_params: Vec<String>,
        methods: Vec<InterfaceMethodSig>,
    },
    Try {
        body: Vec<Stmt>,
        handlers: Vec<HandleClause>,
        finally_body: Option<Vec<Stmt>>,
    },
    Throw {
        expr: Option<Expr>,
    },
    Unsafe {
        body: Vec<Stmt>,
    },
    Arena {
        binding: Option<String>,
        body: Vec<Stmt>,
    },
    Import(ImportItem),
    Export(Box<Stmt>),
    Return {
        values: Vec<Expr>,
    },
    Yield {
        value: Option<Expr>,
    },
    Skip,
    Stop,
    Pass,
    ExprStmt(Expr),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
}

impl Expr {
    pub fn new(kind: ExprKind, span: Span) -> Self {
        Self { kind, span }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOp {
    Neg,
    Not,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    FloorDiv,
    Mod,
    Pow,
    Eq,
    NotEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    And,
    Or,
    In,
    Is,
    BitOr,
    BitAnd,
    BitXor,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CallArg {
    pub name: Option<String>,
    pub value: Expr,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ExprKind {
    Int(i64),
    BigInt(String),
    Float(f64),
    Imag(f64),
    Bool(bool),
    Str(String),
    Null,
    Ident(String),
    Super,
    List(Vec<Expr>),
    Tuple(Vec<Expr>),
    Set(Vec<Expr>),
    Map(Vec<(Expr, Expr)>),
    Unary {
        op: UnaryOp,
        expr: Box<Expr>,
    },
    Await(Box<Expr>),
    Spawn(Box<Expr>),
    ChannelInit(Option<TypeExpr>),
    GenericInst {
        target: Box<Expr>,
        type_args: Vec<TypeExpr>,
    },
    Binary {
        left: Box<Expr>,
        op: BinaryOp,
        right: Box<Expr>,
    },
    Call {
        callee: Box<Expr>,
        args: Vec<CallArg>,
    },
    MethodCall {
        target: Box<Expr>,
        method: String,
        args: Vec<CallArg>,
    },
    FieldAccess {
        target: Box<Expr>,
        field: String,
    },
    Lambda {
        params: Vec<Param>,
        body: Box<Expr>,
    },
    Take {
        expr: Box<Expr>,
        var: String,
        iter: Box<Expr>,
        extra_clauses: Vec<(String, Expr)>,
        filter: Option<Box<Expr>>,
    },
    Index {
        target: Box<Expr>,
        index: Box<Expr>,
    },
    Slice {
        target: Box<Expr>,
        start: Option<Box<Expr>>,
        stop: Option<Box<Expr>>,
        step: Option<Box<Expr>>,
    },
    Range {
        start: Option<Box<Expr>>,
        stop: Box<Expr>,
        step: Option<Box<Expr>>,
    },
}
