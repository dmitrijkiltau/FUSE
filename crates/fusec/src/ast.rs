use crate::span::Span;
use serde::{Deserialize, Serialize};

pub type Doc = String;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Program {
    pub requires: Vec<RequireDecl>,
    pub items: Vec<Item>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Capability {
    Db,
    Crypto,
    Network,
    Time,
    Fs,
}

impl Capability {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "db" => Some(Self::Db),
            "crypto" => Some(Self::Crypto),
            "network" => Some(Self::Network),
            "time" => Some(Self::Time),
            "fs" => Some(Self::Fs),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Db => "db",
            Self::Crypto => "crypto",
            Self::Network => "network",
            Self::Time => "time",
            Self::Fs => "fs",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RequireDecl {
    pub capability: Capability,
    pub span: Span,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Item {
    Import(ImportDecl),
    Type(TypeDecl),
    Enum(EnumDecl),
    Interface(InterfaceDecl),
    Impl(ImplDecl),
    Fn(FnDecl),
    Component(ComponentDecl),
    Service(ServiceDecl),
    Config(ConfigDecl),
    App(AppDecl),
    Migration(MigrationDecl),
    Test(TestDecl),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Ident {
    pub name: String,
    pub span: Span,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StringLit {
    pub value: String,
    pub span: Span,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ImportDecl {
    pub spec: ImportSpec,
    pub span: Span,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum ImportSpec {
    Module {
        name: Ident,
    },
    ModuleFrom {
        name: Ident,
        path: StringLit,
    },
    NamedFrom {
        names: Vec<Ident>,
        path: StringLit,
    },
    AliasFrom {
        name: Ident,
        alias: Ident,
        path: StringLit,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TypeDecl {
    pub name: Ident,
    pub fields: Vec<FieldDecl>,
    pub derive: Option<TypeDerive>,
    pub doc: Option<Doc>,
    pub span: Span,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TypeDerive {
    pub base: Ident,
    pub without: Vec<Ident>,
    pub span: Span,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FieldDecl {
    pub name: Ident,
    pub ty: TypeRef,
    pub default: Option<Expr>,
    pub span: Span,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EnumDecl {
    pub name: Ident,
    pub variants: Vec<EnumVariant>,
    pub doc: Option<Doc>,
    pub span: Span,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EnumVariant {
    pub name: Ident,
    pub payload: Vec<TypeRef>,
    pub span: Span,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InterfaceDecl {
    pub name: Ident,
    pub members: Vec<InterfaceMember>,
    pub doc: Option<Doc>,
    pub span: Span,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TypeParam {
    pub name: Ident,
    pub span: Span,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WhereConstraint {
    pub type_param: Ident,
    pub interface: Ident,
    pub span: Span,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InterfaceMember {
    pub name: Ident,
    pub type_params: Vec<TypeParam>,
    pub params: Vec<Param>,
    pub ret: Option<TypeRef>,
    pub where_clause: Vec<WhereConstraint>,
    pub span: Span,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ImplDecl {
    pub interface: Ident,
    pub target: Ident,
    pub methods: Vec<FnDecl>,
    pub doc: Option<Doc>,
    pub span: Span,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FnDecl {
    pub name: Ident,
    pub type_params: Vec<TypeParam>,
    pub params: Vec<Param>,
    pub ret: Option<TypeRef>,
    pub where_clause: Vec<WhereConstraint>,
    pub body: Block,
    pub doc: Option<Doc>,
    pub span: Span,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Param {
    pub name: Ident,
    pub ty: TypeRef,
    pub default: Option<Expr>,
    pub span: Span,
}

/// A named slot declared inside a component body.
/// `slot header: String = "default"?`
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SlotDecl {
    pub name: Ident,
    pub ty: Option<TypeRef>,
    pub default: Option<Expr>,
    pub span: Span,
}

/// A slot fill provided at a component call site.
/// `header: "User Profile"` inside the indented call body.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SlotFill {
    pub name: Ident,
    pub value: Expr,
    pub span: Span,
}

/// A component declaration: `component Name: Block`
///
/// The body has implicit bindings `attrs: Map<String, String>` and
/// `children: List<Html>`. The component always returns `Html`.
/// This is the enforced signature — equivalent to
/// `fn Name(attrs: Map<String, String>, children: List<Html>) -> Html`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ComponentDecl {
    pub name: Ident,
    pub type_params: Vec<TypeParam>,
    pub params: Vec<Param>,
    pub where_clause: Vec<WhereConstraint>,
    pub slots: Vec<SlotDecl>,
    pub body: Block,
    pub doc: Option<Doc>,
    pub span: Span,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ServiceDecl {
    pub name: Ident,
    pub base_path: StringLit,
    pub routes: Vec<RouteDecl>,
    pub doc: Option<Doc>,
    pub span: Span,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RouteDecl {
    pub verb: HttpVerb,
    pub path: StringLit,
    pub body_type: Option<TypeRef>,
    pub body_span: Option<Span>,
    pub form_type: Option<TypeRef>,
    pub form_span: Option<Span>,
    pub ret_type: TypeRef,
    pub body: Block,
    pub span: Span,
    #[serde(default)]
    pub no_openapi: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum HttpVerb {
    Get,
    Post,
    Put,
    Patch,
    Delete,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ConfigDecl {
    pub name: Ident,
    pub fields: Vec<ConfigField>,
    pub doc: Option<Doc>,
    pub span: Span,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ConfigField {
    pub name: Ident,
    pub ty: TypeRef,
    pub value: Expr,
    pub span: Span,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AppDecl {
    pub name: StringLit,
    pub body: Block,
    pub doc: Option<Doc>,
    pub span: Span,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MigrationDecl {
    pub name: String,
    pub body: Block,
    pub doc: Option<Doc>,
    pub span: Span,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TestDecl {
    pub name: StringLit,
    pub body: Block,
    pub doc: Option<Doc>,
    pub span: Span,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Block {
    pub stmts: Vec<Stmt>,
    pub span: Span,
}

/// An annotation applied to a statement, e.g. `@raw_query("justification")`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StmtAnnotation {
    pub name: String,
    pub arg: Option<String>,
    pub span: Span,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Stmt {
    pub kind: StmtKind,
    pub span: Span,
    #[serde(default)]
    pub annotation: Option<StmtAnnotation>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum StmtKind {
    Let {
        name: Ident,
        ty: Option<TypeRef>,
        expr: Expr,
    },
    Var {
        name: Ident,
        ty: Option<TypeRef>,
        expr: Expr,
    },
    Assign {
        target: Expr,
        expr: Expr,
    },
    Return {
        expr: Option<Expr>,
    },
    If {
        cond: Expr,
        then_block: Block,
        else_if: Vec<(Expr, Block)>,
        else_block: Option<Block>,
    },
    Match {
        expr: Expr,
        cases: Vec<(Pattern, Block)>,
    },
    For {
        pat: Pattern,
        iter: Expr,
        block: Block,
    },
    While {
        cond: Expr,
        block: Block,
    },
    Transaction {
        block: Block,
    },
    Expr(Expr),
    Break,
    Continue,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum ExprKind {
    Literal(Literal),
    Ident(Ident),
    Binary {
        op: BinaryOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    Unary {
        op: UnaryOp,
        expr: Box<Expr>,
    },
    Call {
        callee: Box<Expr>,
        args: Vec<CallArg>,
        #[serde(default)]
        type_args: Vec<TypeRef>,
        #[serde(default)]
        slot_fills: Vec<SlotFill>,
    },
    Member {
        base: Box<Expr>,
        name: Ident,
    },
    OptionalMember {
        base: Box<Expr>,
        name: Ident,
    },
    Index {
        base: Box<Expr>,
        index: Box<Expr>,
    },
    OptionalIndex {
        base: Box<Expr>,
        index: Box<Expr>,
    },
    StructLit {
        name: Ident,
        fields: Vec<StructField>,
    },
    ListLit(Vec<Expr>),
    MapLit(Vec<(Expr, Expr)>),
    InterpString(Vec<InterpPart>),
    Coalesce {
        left: Box<Expr>,
        right: Box<Expr>,
    },
    BangChain {
        expr: Box<Expr>,
        error: Option<Box<Expr>>,
    },
    Spawn {
        block: Block,
    },
    /// Internal-only HTML block control expression produced by parser sugar.
    /// Evaluates to `List<Html>` at runtime.
    HtmlIf {
        cond: Box<Expr>,
        then_children: Vec<Expr>,
        else_if: Vec<(Expr, Vec<Expr>)>,
        else_children: Vec<Expr>,
    },
    /// Internal-only HTML block control expression produced by parser sugar.
    /// Evaluates to `List<Html>` at runtime.
    HtmlFor {
        pat: Pattern,
        iter: Box<Expr>,
        body_children: Vec<Expr>,
    },
    Await {
        expr: Box<Expr>,
    },
    Box {
        expr: Box<Expr>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum InterpPart {
    Text(String),
    Expr(Expr),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CallArg {
    pub name: Option<Ident>,
    pub value: Expr,
    pub span: Span,
    #[serde(default)]
    pub comma_before: Option<Span>,
    #[serde(default)]
    pub is_block_sugar: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StructField {
    pub name: Ident,
    pub value: Expr,
    pub span: Span,
    #[serde(default)]
    pub comma_before: Option<Span>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Literal {
    Int(i64),
    Float(f64),
    Bool(bool),
    String(String),
    Null,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum BinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Eq,
    NotEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    And,
    Or,
    Range,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum UnaryOp {
    Neg,
    Not,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TypeRef {
    pub kind: TypeRefKind,
    pub span: Span,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum TypeRefKind {
    Simple(Ident),
    Generic {
        base: Ident,
        args: Vec<TypeRef>,
    },
    Optional(Box<TypeRef>),
    Result {
        ok: Box<TypeRef>,
        err: Option<Box<TypeRef>>,
    },
    Refined {
        base: Ident,
        args: Vec<Expr>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Pattern {
    pub kind: PatternKind,
    pub span: Span,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum PatternKind {
    Wildcard,
    Literal(Literal),
    Ident(Ident),
    EnumVariant {
        name: Ident,
        args: Vec<Pattern>,
    },
    Struct {
        name: Ident,
        fields: Vec<PatternField>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PatternField {
    pub name: Ident,
    pub pat: Box<Pattern>,
    pub span: Span,
}
