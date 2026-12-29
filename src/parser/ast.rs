// Quazi Programming Language
// Copyright (c) 2026 quazilang
// SPDX-License-Identifier: 0BSD

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub line: usize,
    pub col: usize,
    pub start: usize,
    pub end: usize,
}

impl Span {
    pub fn new(line: usize, col: usize, start: usize, end: usize) -> Self {
        Self {
            line,
            col,
            start,
            end,
        }
    }

    pub fn merge(a: Span, b: Span) -> Self {
        let (line, col, start) = if a.start <= b.start {
            (a.line, a.col, a.start)
        } else {
            (b.line, b.col, b.start)
        };
        let end = a.end.max(b.end);
        Self {
            line,
            col,
            start,
            end,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Spanned<T> {
    pub node: T,
    pub span: Span,
}

impl<T> Spanned<T> {
    pub fn new(node: T, span: Span) -> Self {
        Self { node, span }
    }
}

#[derive(Debug, Clone)]
pub enum Literal {
    /// Unsigned source magnitude. Negative values are represented by `Neg`.
    Int(u64),
    Float(f64),
    String(String),
    Bytes(Vec<u8>),
    Bool(bool),
}

#[derive(Debug, Clone)]
pub enum UnaryOpKind {
    Neg,    // -x
    Not,    // !x
    Ref,    // &x  (take shared address)
    RefMut, // &x! (take exclusive address)
    Deref,  // *x (dereference)
}

#[derive(Debug, Clone)]
pub enum BinOpKind {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Lt,
    Gt,
    LtEq,
    GtEq,
    EqEq,
    NotEq,
    AndAnd,
    OrOr,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    Pow,
}

#[derive(Debug, Clone)]
pub enum CompoundAssignOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
}

#[derive(Debug, Clone)]
pub enum IncDecOp {
    Inc,
    Dec,
}

#[derive(Debug, Clone)]
pub enum ExprKind {
    Literal(Literal),
    Ident(String),
    Group(Box<Expr>),
    /// `...values` as the last call argument forwards a variadic parameter
    /// as the callee's variadic tail.
    Spread(Box<Expr>),

    Unary {
        op: UnaryOpKind,
        expr: Box<Expr>,
    },

    Cast {
        expr: Box<Expr>,
        ty: Type,
    },

    Binary {
        left: Box<Expr>,
        op: BinOpKind,
        right: Box<Expr>,
    },

    Assign {
        target: Box<Expr>,
        value: Box<Expr>,
    },

    Call {
        callee: Box<Expr>,
        type_args: Vec<Type>,
        args: Vec<Expr>,
        named_args: Vec<(String, Expr)>,
    },

    Field {
        object: Box<Expr>,
        name: String,
    },

    StructInit {
        name: String,
        fields: Vec<(String, Expr)>,
    },

    MethodCall {
        object: Box<Expr>,
        method: String,
        type_args: Vec<Type>,
        args: Vec<Expr>,
        named_args: Vec<(String, Expr)>,
    },

    Match {
        scrutinee: Box<Expr>,
        arms: Vec<MatchArm>,
    },

    CompoundAssign {
        target: Box<Expr>,
        op: CompoundAssignOp,
        value: Box<Expr>,
    },

    IncDec {
        expr: Box<Expr>,
        op: IncDecOp,
        prefix: bool,
    },

    ArrayLit(Vec<Expr>),

    Index {
        object: Box<Expr>,
        indices: Vec<Expr>,
    },

    /// `expr?` — try operator: unwrap Ok/Some or early-return Err/None.
    Try {
        expr: Box<Expr>,
    },

    /// `|params| expr` — closure expression.
    Closure {
        params: Vec<String>,
        body: Box<Expr>,
        /// Called exactly once (the `qo f(args)` lowering): owned captures
        /// move into the environment and the body consumes them.
        once: bool,
    },
}

pub type Expr = Spanned<ExprKind>;

#[derive(Debug, Clone)]
pub enum LiteralValue {
    /// Negative only for a constant's 64 bits (`resolve_compile_time_constants`).
    Int(i128),
    Float(f64),
    Str(String),
    Bool(bool),
}

#[derive(Debug, Clone)]
pub enum PatternKind {
    Wildcard,
    Bind(String),
    /// `ref name` (D-047): binds a reference to the matched part through a
    /// reference scrutinee (`&T` through `&E`, `&T!` through `&E!`).
    RefBind(String),
    Literal(LiteralValue),
    Variant {
        enum_name: Option<String>,
        variant: String,
        sub_patterns: Vec<Pattern>,
    },
    /// `Point { x, y: 0, .. }`: destructure a struct value. A field written
    /// without `:` binds a variable of the same name; `rest` is `..`.
    Struct {
        name: String,
        fields: Vec<(String, Pattern)>,
        rest: bool,
    },
}

pub type Pattern = Spanned<PatternKind>;

/// Whether a `match` arm's expression is an assignment (`x = v`, `x += v`).
/// Such an arm has type `void` (asks.txt В55 -> А, plan C20bi): its value
/// is never the match's, so a discarded `match` does not take the assigned
/// value from its target.
pub fn is_assignment_arm(expr: &Expr) -> bool {
    let mut inner = &expr.node;
    while let ExprKind::Group(group) = inner {
        inner = &group.node;
    }
    matches!(inner, ExprKind::Assign { .. } | ExprKind::CompoundAssign { .. })
}

/// The prefix of the hidden variables that bind `qo f(args)` arguments
/// before the spawn (`parse_qo`, D-019). `#` cannot occur in a source
/// identifier, so user code can neither name nor shadow them; the checks
/// that treat them specially rely on that.
pub const QO_ARGUMENT_PREFIX: &str = "qo#arg";

/// Whether `name` is a hidden `qo` argument variable (`QO_ARGUMENT_PREFIX`).
pub fn is_qo_argument_name(name: &str) -> bool {
    name.starts_with(QO_ARGUMENT_PREFIX)
}

/// Collect all `Bind` names from a pattern tree (recursive).
pub fn collect_pattern_bindings(sub_patterns: &[Pattern]) -> Vec<String> {
    let mut out = Vec::new();
    for p in sub_patterns {
        match &p.node {
            PatternKind::Bind(name) | PatternKind::RefBind(name) => out.push(name.clone()),
            PatternKind::Wildcard | PatternKind::Literal(_) => {}
            PatternKind::Variant {
                sub_patterns: inner,
                ..
            } => {
                out.extend(collect_pattern_bindings(inner));
            }
            PatternKind::Struct { fields, .. } => {
                for (_, field) in fields {
                    out.extend(collect_pattern_bindings(std::slice::from_ref(field)));
                }
            }
        }
    }
    out
}

/// The names a pattern binds with `ref` (D-047), recursively.
pub fn pattern_ref_bindings(pattern: &Pattern) -> Vec<String> {
    match &pattern.node {
        PatternKind::RefBind(name) => vec![name.clone()],
        PatternKind::Bind(_) | PatternKind::Wildcard | PatternKind::Literal(_) => vec![],
        PatternKind::Variant { sub_patterns, .. } => sub_patterns.iter().flat_map(pattern_ref_bindings).collect(),
        PatternKind::Struct { fields, .. } => fields.iter().flat_map(|(_, sub)| pattern_ref_bindings(sub)).collect(),
    }
}

pub fn pattern_all_bindings(pattern: &Pattern) -> Vec<String> {
    match &pattern.node {
        PatternKind::Bind(name) | PatternKind::RefBind(name) => vec![name.clone()],
        PatternKind::Wildcard | PatternKind::Literal(_) => vec![],
        PatternKind::Variant { sub_patterns, .. } => collect_pattern_bindings(sub_patterns),
        PatternKind::Struct { .. } => collect_pattern_bindings(std::slice::from_ref(pattern)),
    }
}

#[derive(Debug, Clone)]
pub struct MatchArm {
    pub pattern: Pattern,
    /// Optional guard clause: `pattern if guard_expr => expr`
    pub guard: Option<Expr>,
    pub expr: Expr,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum TypeKind {
    Int8,
    Int16,
    Int32,
    Int64,
    Uint8,
    Uint16,
    Uint32,
    Uint64,
    Isize,
    Usize,
    Float16,
    Float32,
    Float64,
    Bool,
    Str,
    /// Immutable length-carrying byte string produced by `b"..."`/`br"..."`.
    Bytes,
    Void,
    /// Internal semantic error sentinel. The parser never produces this type.
    /// It suppresses follow-on diagnostics after an earlier error and must not
    /// survive into executable code or a public interface.
    Error,
    Named {
        name: String,
        type_args: Vec<Type>,
    },
    /// `[T; N]` — fixed-size stack-allocated array.
    Array {
        elem_ty: Box<Type>,
        len: u64,
    },
    /// `[T; ..]` — a final C flexible array member with no size contribution.
    FlexibleArray {
        elem_ty: Box<Type>,
    },
    /// `[T]` — unsized slice (fat pointer: ptr + len, resolved later).
    Slice {
        elem_ty: Box<Type>,
    },
    /// `&T` — shared reference.
    Ref {
        inner: Box<Type>,
    },
    /// `&T!` — exclusive reference.
    MutRef {
        inner: Box<Type>,
    },
    /// `*T` — raw pointer for reading, `*T!` for reading and writing
    /// (unsafe to dereference).
    RawPtr {
        inner: Box<Type>,
        exclusive: bool,
    },
    /// `!` — never type; function that never returns.
    Never,
    /// `fn(T, U) -> V` — function pointer type.
    Fn {
        params: Vec<Type>,
        return_ty: Box<Type>,
    },
    /// Raw C ABI function pointer, introduced by `@repr(C) type X = fn(...) ...`.
    CFn {
        params: Vec<Type>,
        return_ty: Box<Type>,
    },
    /// `dyn Trait` — fat pointer (data ptr + vtable ptr) for dynamic dispatch.
    Dyn {
        trait_name: String,
    },
}

impl std::fmt::Display for TypeKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TypeKind::Int8 => write!(f, "i8"),
            TypeKind::Int16 => write!(f, "i16"),
            TypeKind::Int32 => write!(f, "i32"),
            TypeKind::Int64 => write!(f, "i64"),
            TypeKind::Uint8 => write!(f, "u8"),
            TypeKind::Uint16 => write!(f, "u16"),
            TypeKind::Uint32 => write!(f, "u32"),
            TypeKind::Uint64 => write!(f, "u64"),
            TypeKind::Isize => write!(f, "isize"),
            TypeKind::Usize => write!(f, "usize"),
            TypeKind::Float16 => write!(f, "f16"),
            TypeKind::Float32 => write!(f, "f32"),
            TypeKind::Float64 => write!(f, "f64"),
            TypeKind::Bool => write!(f, "bool"),
            TypeKind::Str => write!(f, "str"),
            TypeKind::Bytes => write!(f, "bytes"),
            TypeKind::Void => write!(f, "void"),
            TypeKind::Error => write!(f, "<error>"),
            TypeKind::Named { name, type_args } => {
                if type_args.is_empty() {
                    write!(f, "{}", name)
                } else {
                    write!(f, "{}[", name)?;
                    for (i, arg) in type_args.iter().enumerate() {
                        if i > 0 {
                            write!(f, ", ")?;
                        }
                        write!(f, "{}", arg.node)?;
                    }
                    write!(f, "]")
                }
            }
            TypeKind::Array { elem_ty, len } => write!(f, "[{}; {}]", elem_ty.node, len),
            TypeKind::FlexibleArray { elem_ty } => write!(f, "[{}; ..]", elem_ty.node),
            TypeKind::Slice { elem_ty } => write!(f, "[{}]", elem_ty.node),
            TypeKind::Ref { inner } => write!(f, "&{}", inner.node),
            // `&*T!` reads as a shared reference to a writable pointer; an
            // exclusive reference to a read-only pointer has no source
            // spelling and prints with parentheses.
            TypeKind::MutRef { inner } => match &inner.node {
                TypeKind::RawPtr { exclusive: false, .. } => write!(f, "&({})!", inner.node),
                _ => write!(f, "&{}!", inner.node),
            },
            TypeKind::RawPtr { inner, exclusive } => {
                // `**T!` lexes as `*(*T)!`; a writable inner pointer needs a
                // space so it reparses as `*(*T!)`.
                // Likewise `*&T!` reads as a pointer to `&T!`.
                if *exclusive && matches!(inner.node, TypeKind::Ref { .. }) {
                    return write!(f, "*({})!", inner.node);
                }
                let separator = match &inner.node {
                    TypeKind::RawPtr { exclusive: true, .. } => " ",
                    _ => "",
                };
                write!(f, "*{separator}{}{}", inner.node, if *exclusive { "!" } else { "" })
            }
            TypeKind::Never => write!(f, "!"),
            TypeKind::Fn { params, return_ty } => {
                write!(f, "fn(")?;
                for (i, p) in params.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{}", p.node)?;
                }
                write!(f, ") {}", return_ty.node)
            }
            TypeKind::CFn { params, return_ty } => {
                write!(f, "C fn(")?;
                for (i, p) in params.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{}", p.node)?;
                }
                write!(f, ") {}", return_ty.node)
            }
            TypeKind::Dyn { trait_name } => write!(f, "dyn {}", trait_name),
        }
    }
}

pub type Type = Spanned<TypeKind>;

// ── Attributes ────────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub enum AttrVal {
    Str(String),
    Int(u64),
    Ident(String),
}

#[derive(Debug, Clone)]
pub enum AttrArg {
    Positional(AttrVal),
    KeyValue(String, AttrVal),
}

#[derive(Debug, Clone)]
pub struct Attribute {
    pub name: String,
    pub args: Vec<AttrArg>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum ForIter {
    /// `start .. end` (exclusive upper bound) or `start ..= end` (inclusive).
    Range {
        start: Box<Expr>,
        end: Box<Expr>,
        inclusive: bool,
    },
    /// any other expression: array, map, iterator call, etc.
    Iter(Box<Expr>),
}

#[derive(Debug, Clone)]
pub enum ForLoop {
    /// `for var e : collection {}` / `for var i : 0..10 {}`
    /// `var_spans[i]` is the source span of `vars[i]`.
    Each {
        vars: Vec<String>,
        var_spans: Vec<Span>,
        iter: ForIter,
    },
    /// `for [init;] [cond;] [update] {}`  — C-style
    CStyle {
        init: Option<Box<Stmt>>,
        condition: Option<Expr>,
        update: Option<Expr>,
    },
    /// `for [cond] {}` — while-like (condition = None means infinite)
    Cond { condition: Option<Expr> },
}

#[derive(Debug, Clone)]
pub struct Param {
    pub name: String,
    pub name_span: Span,
    pub ty: Type,
    pub variadic: bool,
    pub attributes: Vec<Attribute>,
}

/// A named member of a struct or union.
///
/// Attributes are intentionally preserved without language-level interpretation.
/// Libraries and source tools may assign meaning to them while every parser can
/// still represent attributes it does not recognize.
#[derive(Debug, Clone)]
pub struct AggregateField {
    pub name: String,
    pub ty: Type,
    pub is_const: bool,
    /// Optional C bit width, meaningful only for `@repr(C)` aggregates.
    pub bit_width: Option<u8>,
    pub attributes: Vec<Attribute>,
}

#[derive(Debug, Clone)]
pub enum StmtKind {
    Var {
        name: String,
        ty: Option<Type>,
        value: Option<Expr>,
        attributes: Vec<Attribute>,
    },
    Const {
        name: String,
        ty: Option<Type>,
        value: Expr,
        attributes: Vec<Attribute>,
    },
    Return(Option<Expr>),
    If {
        condition: Expr,
        then_block: Block,
        else_if: Vec<(Expr, Block)>,
        else_block: Option<Block>,
    },
    /// Unified `for` loop — all loop forms.
    For {
        kind: ForLoop,
        body: Block,
    },
    Break,
    Continue,
    ExprStmt(Expr),
    /// `@cfg(key = "value") { ... }` — compile-time conditional block.
    CfgBlock {
        condition: Attribute,
        body: Block,
    },
    /// `unsafe { ... }` — unsafe block.
    UnsafeBlock {
        body: Block,
    },
}

pub type Stmt = Spanned<StmtKind>;

#[derive(Debug, Clone)]
pub struct Block {
    pub stmts: Vec<Stmt>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct ImportPath {
    pub path: Vec<String>,
    /// Source spans for `path`, in the same order as its segments.
    pub path_spans: Vec<Span>,
    pub items: ImportItems,
    /// Exact source spans of imported identifier selectors. A single or
    /// aliased import has one entry; a braced import has one per listed
    /// selector. Wildcard imports have no identifier selector and are empty.
    pub selector_spans: Vec<Span>,
    /// Exact source span of the local alias, when the import has one.
    pub alias_span: Option<Span>,
    /// Attributes attached to this import, including target-selection `@cfg`.
    pub attributes: Vec<Attribute>,
    pub span: Span,
    pub pub_import: bool,
    /// True when the import starts with `./` — forces local-only file resolution,
    /// bypassing the module resolver. Resolves relative to the importing file's directory.
    pub relative: bool,
}

#[derive(Debug, Clone)]
pub enum ImportItems {
    Single(String),
    Multiple(Vec<String>),
    Aliased(String, String),
    All,
}

#[derive(Debug, Clone)]
pub struct TraitMethod {
    pub name: String,
    pub generic_params: Vec<String>,
    /// Parameter names are preserved so `self` remains distinguishable from
    /// ordinary arguments in QZI interfaces and dynamic-call checking.
    pub param_names: Vec<String>,
    pub params: Vec<Type>,
    pub return_ty: Type,
    /// `@associated` marks a method without a receiver, called through the
    /// type (`T.from_json(text)`); other methods without `self` keep the
    /// legacy implicit receiver.
    pub attributes: Vec<Attribute>,
    pub span: Span,
}

impl TraitMethod {
    pub fn is_associated(&self) -> bool {
        self.attributes.iter().any(|attribute| attribute.name == "associated")
    }
}

#[derive(Debug, Clone)]
pub struct EnumVariant {
    pub name: String,
    pub payload_types: Vec<Type>,
    pub attributes: Vec<Attribute>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum ItemKind {
    Fn {
        name: String,
        /// Exact source span of the declared name. Synthetic compiler-generated
        /// functions have no source spelling and use `None`.
        name_span: Option<Span>,
        generic_params: Vec<String>,
        params: Vec<Param>,
        return_ty: Type,
        body: Option<Block>,
        attributes: Vec<Attribute>,
        unsafe_fn: bool,
        pub_fn: bool,
        /// True when the function ends with a bare `...` (C-style variadic, `@api` only).
        /// Distinct from Quazi variadics which require `...name: Type`.
        c_variadic: bool,
    },
    Struct {
        name: String,
        generic_params: Vec<String>,
        fields: Vec<AggregateField>,
        is_union: bool,
        attributes: Vec<Attribute>,
        public: bool,
    },
    Trait {
        name: String,
        generic_params: Vec<String>,
        methods: Vec<TraitMethod>,
        attributes: Vec<Attribute>,
        public: bool,
    },
    Enum {
        name: String,
        generic_params: Vec<String>,
        variants: Vec<EnumVariant>,
        attributes: Vec<Attribute>,
        public: bool,
    },
    Impl {
        trait_ty: Option<Type>, // None = inherent impl (`impl Type { }`)
        for_ty: Type,
        methods: Vec<Item>,
    },
    Import(ImportPath),
    TypeAlias {
        name: String,
        generic_params: Vec<String>,
        aliased_type: Type,
        attributes: Vec<Attribute>,
        public: bool,
    },
    ForeignGlobal {
        name: String,
        ty: Type,
        attributes: Vec<Attribute>,
        public: bool,
    },
    /// Module-level `[pub] const NAME: T = constant expression;` (В20А): a
    /// compile-time value substituted at every use.
    Const {
        name: String,
        ty: Type,
        value: Expr,
        attributes: Vec<Attribute>,
        public: bool,
    },
}

pub type Item = Spanned<ItemKind>;

#[derive(Debug, Clone)]
pub struct Program {
    pub items: Vec<Item>,
    pub span: Option<Span>,
}
