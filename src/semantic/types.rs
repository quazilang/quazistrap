// Quazi Programming Language
// Copyright (c) 2026 quazilang
// SPDX-License-Identifier: 0BSD

use std::collections::HashMap;

use crate::parser::ast::{Span, TypeKind};

/// Loader evidence for an imported type spelling, in merged-source coordinates.
#[derive(Debug, Clone)]
pub struct SourceTypeImport {
    pub selector_span: Span,
    pub source_name: String,
    pub target_path: String,
    pub target_name: String,
}

#[derive(Debug, Clone)]
pub struct SourceFile {
    pub path: String,
    /// Logical package/module namespace when it cannot be derived from the file name.
    pub module_name: Option<String>,
    /// True only on the canonical loader-selected implicit prelude entry.
    pub implicit_prelude: bool,
    /// Original declaration exported as String by the loader-selected prelude.
    /// Present only on the defining source file; never inferred from its path.
    pub runtime_string: Option<String>,
    /// Original function exported as `panic` by the loader-selected prelude.
    /// Only calls resolved to this declaration receive the hidden location ABI.
    pub runtime_panic: Option<String>,
    /// Import selectors and namespace members resolved to defining sources.
    pub type_imports: Vec<SourceTypeImport>,
    pub start: usize,
    pub end: usize,
    pub line_start: usize,
}

impl SourceFile {
    pub fn contains(&self, span: Span) -> bool {
        self.start <= span.start && span.start < self.end
    }

    pub fn line_col(&self, span: Span) -> (usize, usize) {
        (span.line.saturating_sub(self.line_start) + 1, span.col)
    }

    pub fn label(&self, span: Span) -> String {
        let (line, col) = self.line_col(span);
        format!("{}:{}:{}", self.path, line, col)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SymbolKind {
    Function,
    Variable { mutable: bool },
    Parameter,
    TypeName,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ConstValue {
    Int(i64),
    Float(f64),
    String(String),
    Bool(bool),
}

impl std::fmt::Display for ConstValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConstValue::Int(v) => write!(f, "{}", v),
            ConstValue::Float(v) => write!(f, "{}", v),
            ConstValue::String(v) => write!(f, "\"{}\"", v),
            ConstValue::Bool(v) => write!(f, "{}", v),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Symbol {
    pub kind: SymbolKind,
    pub ty: Option<TypeKind>,
    pub span: Span,
    pub params: Vec<TypeKind>,
    pub used: bool,
    pub initialized: bool,
    pub is_import: bool,
    pub import_path: Option<String>,
    pub const_value: Option<ConstValue>,
    pub variadic: bool,
    pub attributes: Vec<String>,
    pub public: bool,
    pub unsafe_fn: bool,
    pub generic_params: Vec<String>,
}

/// How an operator expression is lowered (D-035).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OperatorCall {
    /// A prelude function of both operands.
    Function(String),
    /// A method of the left operand taking the right one.
    Method(String),
    /// `s += x` on a `String` place: `s.push_str(x)`, with `x.as_str()`
    /// when `x` is an owned `String`.
    Append { owned_value: bool },
}

#[derive(Debug, Clone)]
pub struct SemanticError {
    pub code: &'static str,
    pub message: String,
    pub span: Span,
}

impl SemanticError {
    pub fn render(&self, source: &str) -> String {
        render_diag("error", self.code, &self.message, self.span, source)
    }

    pub fn render_with_source_files(&self, source: &str, files: &[SourceFile]) -> String {
        render_diag_with_source_files("error", self.code, &self.message, self.span, source, files)
    }
}

impl std::fmt::Display for SemanticError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "error[{}]: {} at {}:{}",
            self.code, self.message, self.span.line, self.span.col
        )
    }
}

#[derive(Debug, Clone)]
pub struct SemanticWarning {
    pub code: &'static str,
    pub message: String,
    pub span: Span,
    pub suggestions: Vec<String>,
}

impl SemanticWarning {
    pub fn render(&self, source: &str) -> String {
        let mut out = render_diag("warning", self.code, &self.message, self.span, source);
        for s in &self.suggestions {
            out.push_str(&format!("\n  \x1b[2mhint:\x1b[0m \x1b[36m{}\x1b[0m", s));
        }
        out
    }

    pub fn render_with_source_files(&self, source: &str, files: &[SourceFile]) -> String {
        let mut out = render_diag_with_source_files(
            "warning",
            self.code,
            &self.message,
            self.span,
            source,
            files,
        );
        for s in &self.suggestions {
            out.push_str(&format!("\n  \x1b[2mhint:\x1b[0m \x1b[36m{}\x1b[0m", s));
        }
        out
    }
}

impl std::fmt::Display for SemanticWarning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "warning[{}]: {} at {}:{}",
            self.code, self.message, self.span.line, self.span.col
        )
    }
}

fn render_diag(label: &str, code: &str, message: &str, span: Span, source: &str) -> String {
    render_diag_at(
        label,
        code,
        message,
        span,
        source,
        &format!("{}:{}", span.line, span.col),
        span.line,
    )
}

fn render_diag_with_source_files(
    label: &str,
    code: &str,
    message: &str,
    span: Span,
    source: &str,
    files: &[SourceFile],
) -> String {
    if let Some(file) = files.iter().find(|file| file.contains(span)) {
        let (line, _) = file.line_col(span);
        render_diag_at(label, code, message, span, source, &file.label(span), line)
    } else {
        render_diag(label, code, message, span, source)
    }
}

fn render_diag_at(
    label: &str,
    code: &str,
    message: &str,
    span: Span,
    source: &str,
    location: &str,
    display_line: usize,
) -> String {
    let (lc, cc) = match label {
        "error" => ("\x1b[1;31m", "\x1b[1;31m"),
        "warning" => ("\x1b[1;33m", "\x1b[1;33m"),
        _ => ("\x1b[1m", "\x1b[1m"),
    };
    let mut out = format!(
        "{lc}{label}\x1b[0m\x1b[1m[{code}]\x1b[0m: {message}\n  \x1b[1;34m-->\x1b[0m {location}",
    );
    if let Some(line_text) = source.lines().nth(span.line.saturating_sub(1)) {
        let lnum = display_line.to_string();
        let w = lnum.len();
        let blank = " ".repeat(w);
        let caret_off = span.col.saturating_sub(1);
        // A span continuing past this line (a whole function or loop) is
        // underlined only up to the end of its first line.
        let line_rest = line_text.chars().count().saturating_sub(caret_off).max(1);
        let caret_w = (span.end.saturating_sub(span.start)).clamp(1, line_rest);
        out.push_str(&format!("\n{blank} \x1b[1;34m|\x1b[0m"));
        out.push_str(&format!(
            "\n\x1b[1;34m{lnum}\x1b[0m \x1b[1;34m|\x1b[0m {line_text}"
        ));
        out.push_str(&format!(
            "\n{blank} \x1b[1;34m|\x1b[0m {}{cc}{}\x1b[0m",
            " ".repeat(caret_off),
            "^".repeat(caret_w)
        ));
    }
    out
}

#[derive(Debug, Clone)]
pub struct SemanticSuggestion {
    pub message: String,
    pub span: Option<Span>,
}

/// Validated runtime String layout tied to the loader-selected declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckedStringAbi {
    pub declaration: ResolvedBinding,
    pub data_offset: u16,
}

impl CheckedStringAbi {
    pub fn matches_type(&self, ty: &TypeKind) -> bool {
        matches!(ty, TypeKind::Named { name, type_args }
            if name == &self.declaration.name && type_args.is_empty())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedBinding {
    /// Canonical semantic symbol name, which distinguishes bindings that share
    /// an enclosing declaration span (such as a function and its parameters).
    pub name: String,
    pub span: Span,
    pub kind: SymbolKind,
}

/// A source-backed declaration spelling for a resolved binding. Unlike a
/// symbol's declaration span, `name_span` is limited to the identifier token
/// and is therefore suitable for editor navigation and rename edits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BindingDeclaration {
    pub binding: ResolvedBinding,
    pub name_span: Span,
}

/// A source-backed import selector that resolves to a specific binding. The
/// selector and alias are distinct: renaming the imported declaration updates
/// `selector_span`, while a local alias keeps its spelling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BindingImport {
    pub binding: ResolvedBinding,
    pub selector_span: Span,
    pub alias_span: Option<Span>,
    pub local_name: String,
}

#[derive(Debug, Clone)]
pub struct ExprAnnotation {
    pub span: Span,
    /// Exact source span of the identifier through which this expression
    /// resolves a binding. This differs from `span` for calls and other
    /// compound expressions, whose full span includes arguments or operators.
    /// Tooling uses it for precise navigation and edits.
    pub binding_span: Option<Span>,
    pub ty: Option<TypeKind>,
    pub const_value: Option<ConstValue>,
    pub reachable: bool,
    /// If the expression resolves to a specific function name (e.g. a module-qualified
    /// mangled name), codegen should use this instead of the raw AST identifier.
    pub resolved_fn: Option<String>,
    /// Canonical binding name for an imported C data symbol.
    pub resolved_global: Option<String>,
    /// Declaration span of the binding referenced by this expression. This is
    /// stable across shadowed names and is used by tooling navigation.
    pub resolved_binding: Option<ResolvedBinding>,
    /// If true, codegen should load the value pointed to by this reference expression.
    /// Set when a `&T` expression is used in a context that expects the value `T`.
    pub auto_deref: bool,
    /// The expression is an exported Quazi function coerced to its C adapter address.
    pub c_abi_function: bool,
    /// The concrete value is used where `dyn <trait>` is expected: codegen
    /// wraps it in a trait object for this trait.
    pub dyn_coercion: Option<String>,
    /// `&a` of a fixed array `[T; N]` passed where `[T]` is expected (plan
    /// C15): codegen pairs the array's address with this length `N`.
    pub slice_coercion: Option<u64>,
    /// A `&X!` lent where `&X` is expected, with an `X` whose `&X` may be
    /// a `str` view (`str`, `&str`, a type parameter): where this
    /// specialization's `&X` is one, codegen loads the view out of the
    /// variable `&X!` points to (C20ey, D-030).
    pub exclusive_view_lend: bool,
    /// A `&X!` field or element read through a shared level as `&X`, with
    /// an `X` whose `&X` may be a `str` view (a type parameter): the slot
    /// holds the address of the variable, so where this specialization's
    /// `&X` is a view, codegen loads it (plan C20fx).
    pub shared_exclusive_read: bool,
    /// Generic arguments inferred for a call written without explicit ones
    /// (`id(5)` for `fn id[T](x: T) T`); codegen selects that specialization.
    pub inferred_type_args: Vec<TypeKind>,
}

impl ExprAnnotation {
    /// The declaration a call resolves to: `resolved_fn` without the type
    /// arguments of a specialized generic method (`Q.m` for `Q.m<i64>`).
    /// Facts about functions are recorded per declaration.
    pub fn declared_fn(&self) -> Option<&str> {
        self.resolved_fn.as_deref().map(|name| name.split('<').next().unwrap_or(name))
    }
}

#[derive(Debug, Clone)]
pub struct ConstantEvaluation {
    pub span: Span,
    pub value: ConstValue,
}

#[derive(Debug, Clone)]
pub struct InlineCandidate {
    pub name: String,
    pub span: Span,
    pub reason: String,
}

#[derive(Debug, Clone)]
pub struct ImportInfo {
    pub local_name: String,
    pub full_path: String,
    pub used: bool,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct MathOptimization {
    pub span: Span,
    pub description: String,
    pub result_value: Option<ConstValue>,
}

#[derive(Debug, Clone)]
pub struct LazyImportHint {
    pub import_span: Span,
    pub broad_path: String,
    pub accessed_subpaths: Vec<String>,
    pub suggested_imports: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct AnnotatedProgram {
    pub span: Option<Span>,
    pub item_count: usize,
    pub expr_annotations: Vec<ExprAnnotation>,
    pub constant_evaluations: Vec<ConstantEvaluation>,
}

#[derive(Debug, Clone)]
pub struct SymbolTableEntry {
    pub scope_depth: usize,
    pub name: String,
    pub symbol: Symbol,
}

#[derive(Debug, Clone, Default)]
pub struct SymbolTable {
    pub entries: Vec<SymbolTableEntry>,
}

/// Ownership capability exposed by a callable signature.
///
/// This is compiler-derived signature metadata, not a lifetime annotation and
/// not yet a transitive effect proof. D-014 will compose these facts with
/// proven body effects before any QZI-only safe-reference boundary is allowed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnershipCapability {
    Copy,
    Move,
    SharedBorrow,
    ExclusiveBorrow,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OwnershipResult {
    NoValue,
    Never,
    Value(OwnershipCapability),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VariadicOwnership {
    Erased,
    Elements(OwnershipCapability),
}

/// A compiler-resolved call boundary in a callable's source body. This is a
/// canonical graph input for D-014, not a complete ownership certificate.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum OwnershipCallEffect {
    Direct(String),
    /// A call whose arguments (and receiver) are all literals without
    /// placeholders (`io.println("tail")`, `panic("x")`): whatever the callee
    /// does, it cannot reach the caller's parameters, so it leaves the
    /// caller's effects complete (plan C20f).
    Inert,
    /// Function values, dispatch, foreign/QZI calls, and recovery paths do not
    /// have a closed safe target set yet.
    Opaque,
    /// A call through a `fn` value: entry `n` of the analyzer's
    /// `indirect_call_types`. In a closed program its targets are known
    /// (`closed_function_value_targets`); otherwise it is `Opaque`.
    Indirect(usize),
    /// A dynamic dispatch call through a `dyn Trait` receiver: entry `n` of
    /// the analyzer's `dynamic_call_sites`. In a closed program its targets
    /// are known (`closed_dynamic_targets`); otherwise it is `Opaque`.
    Dynamic(usize),
    /// A declaration has no source body from which effects can be derived.
    Unavailable,
}

/// Deterministic source-body call facts for one declared callable. Direct
/// targets are canonicalized by name; `Opaque` and `Unavailable` retain the
/// conservative boundaries required before a D-014 verifier exists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallableOwnershipBodyEffects {
    pub callable: String,
    pub calls: Vec<OwnershipCallEffect>,
}

/// A source callable identity independent of lossy bytecode name mangling.
/// Type arguments use a tagged structural encoding of alias-resolved types,
/// without source spans (ordinary type display is not injective).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct OwnershipCallableId {
    pub callable: String,
    pub type_arguments: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum OwnershipCallTarget {
    Direct(OwnershipCallableId),
    /// A named target whose declaration or concrete substitution is unavailable.
    Unresolved(OwnershipCallableId),
    Opaque,
    Unavailable,
    /// A `dyn Trait` or `fn`-value call in a closed program: it reaches one
    /// of these implementations, so its effects are their union. A closure
    /// literal that may flow to a `fn` value is not a callable; its body is
    /// a deferred graph of its creator. The call inherits the creator's
    /// global writes and unmodeled effects, and the closure's writes through
    /// its reference parameters (`OwnershipCallable::closure_writes`).
    Closed {
        callees: Vec<OwnershipCallableId>,
        closures: Vec<OwnershipClosureTarget>,
    },
}

/// A closure literal (identified by its source span) reachable through a
/// `fn` value, and the callable whose body creates it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct OwnershipClosureTarget {
    pub creator: OwnershipCallableId,
    pub span: (usize, usize),
    /// The creator is generic: every concrete instance of `creator.callable`
    /// in the graph may have created the closure, so their effects unite.
    pub every_instance: bool,
}

/// Lexical spelling order is independent of declared parameter slot order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OwnershipArgumentRole {
    Receiver,
    Positional(usize),
    Named(String),
}

/// Address formation is syntax evidence, not a granted call capability.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnershipArgumentFormation {
    Value,
    SharedAddress,
    ExclusiveAddress,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OwnershipPlaceStorage {
    Parameter(usize),
    Local,
    Global,
    ClosureParameter,
}

#[derive(Debug, Clone)]
pub struct OwnershipPlaceRoot {
    pub binding: ResolvedBinding,
    pub storage: OwnershipPlaceStorage,
    /// Declaration storage type before expression-level automatic reads.
    pub ty: Option<TypeKind>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnershipDerefKind {
    Shared,
    Exclusive,
    Raw,
    Unknown,
}

#[derive(Debug, Clone)]
pub struct OwnershipIndex {
    pub span: Span,
    pub ty: Option<TypeKind>,
    /// Retain the typed constant bits; do not infer disjointness from it.
    pub constant: Option<ConstValue>,
}

#[derive(Debug, Clone)]
pub enum OwnershipProjection {
    Field(String),
    /// Only builtin fixed-array/slice storage, never a named Index overload.
    Index(Vec<OwnershipIndex>),
    Deref {
        kind: OwnershipDerefKind,
        implicit: bool,
    },
}

#[derive(Debug, Clone)]
pub struct OwnershipPlace {
    pub root: OwnershipPlaceRoot,
    pub projections: Vec<OwnershipProjection>,
}

#[derive(Debug, Clone)]
pub enum OwnershipArgumentValue {
    Place(OwnershipPlace),
    /// A non-place expression, including literals and call results. This does
    /// not assert that it owns storage or has a static lifetime.
    Rvalue,
    Unknown,
}

#[derive(Debug, Clone)]
pub struct OwnershipCallArgument {
    pub span: Span,
    pub role: OwnershipArgumentRole,
    pub parameter_slot: Option<usize>,
    pub ty: Option<TypeKind>,
    pub formation: OwnershipArgumentFormation,
    pub auto_deref: bool,
    pub value: OwnershipArgumentValue,
}

/// Actuals are in lexical order (receiver, positionals, then named spellings).
/// This is not a CFG or a promise about lowering's argument evaluation order.
#[derive(Debug, Clone)]
pub struct OwnershipCallArguments {
    pub actuals: Vec<OwnershipCallArgument>,
    /// Calls nested in closure bodies are deferred source evidence, not
    /// synchronous operations of the enclosing callable.
    pub deferred_closures: Vec<Span>,
}

/// Distinct source sites remain distinct for future argument/provenance work.
#[derive(Debug, Clone)]
pub struct OwnershipCallSite {
    pub span: Span,
    pub target: OwnershipCallTarget,
    /// None means argument evidence was unavailable, not an empty call.
    pub arguments: Option<OwnershipCallArguments>,
}

#[derive(Debug, Clone)]
pub struct OwnershipCallable {
    pub id: OwnershipCallableId,
    pub signature: CallableOwnershipSummary,
    pub calls: Vec<OwnershipCallSite>,
    /// Source statement flow shared by concrete instances of this declaration.
    /// Expressions and implicit effects remain unverified; never a loan proof.
    pub control_flow: Option<std::sync::Arc<super::OwnershipControlFlow>>,
    /// Source parameter effects collected from `control_flow`.
    pub parameter_effects: Option<super::OwnershipParameterEffects>,
    /// For each closure literal this callable creates (by source span): its
    /// parameter positions written through a reference, by its body or a
    /// callee it passes them to.
    pub closure_writes: std::collections::BTreeMap<(usize, usize), std::collections::BTreeSet<usize>>,
    /// Closure of the recorded source calls only. This neither verifies runtime
    /// cleanup/implicit calls nor proves provenance, escapes, or a QZI artifact.
    pub source_calls_closed: bool,
}

/// A deterministic, compiler-derived ownership signature for one declared
/// callable. `source_effects_verified` is a conservative source-only
/// fixed-point proof for the existing call-local loan rule. It deliberately
/// does not validate an artifact. `transitive_effects_verified` therefore
/// remains false until D-014's QZI certificate verifier exists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallableOwnershipSummary {
    pub callable: String,
    pub receiver: Option<OwnershipCapability>,
    pub parameters: Vec<OwnershipCapability>,
    pub variadic: Option<VariadicOwnership>,
    pub result: OwnershipResult,
    pub has_body: bool,
    pub generic_template: bool,
    /// Whether the existing lexical direct-call rule may use this signature
    /// for call-local borrow capabilities. It requires a source-only
    /// transitive direct-call proof, but is not an artifact proof.
    pub direct_call_eligible: bool,
    /// Every resolved call reachable from this source callable is likewise a
    /// verified safe source callable. Opaque, foreign, indirect, variadic,
    /// and unsafe calls make this false conservatively.
    pub source_effects_verified: bool,
    pub transitive_effects_verified: bool,
}

/// Compiler-validated physical storage contract for a generic dense
/// container. This metadata originates exclusively from `@contiguous_elements`
/// and is shared with lowering; consumers must not infer it from a type or
/// accessor name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContiguousElementContract {
    pub element_param_index: usize,
    pub pointer_field: String,
    pub length_field: String,
}

#[derive(Debug, Clone, Default)]
pub struct OptimizationHints {
    pub constant_evaluations: Vec<ConstantEvaluation>,
    pub inline_candidates: Vec<InlineCandidate>,
    pub removable_imports: Vec<String>,
    pub exhaustiveness_checks: usize,
    pub math_optimizations: Vec<MathOptimization>,
    pub lazy_import_hints: Vec<LazyImportHint>,
    /// Functions that are defined and called, but not reachable from `main`.
    pub dead_functions: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DependencyKind {
    Import,
    Call,
}

#[derive(Debug, Clone)]
pub struct DependencyEdge {
    pub from: String,
    pub to: String,
    pub kind: DependencyKind,
}

#[derive(Debug, Clone, Default)]
pub struct DependencyGraph {
    pub edges: Vec<DependencyEdge>,
    /// Cached call adjacency used by whole-program reachability and codegen.
    pub calls_from: HashMap<String, Vec<String>>,
}

#[derive(Debug, Clone)]
pub struct MatchExhaustivenessIssue {
    pub span: Span,
    pub enum_name: String,
    pub missing_variants: Vec<String>,
}

/// Target-independent description of a named C bitfield inside its storage unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BitFieldLayout {
    pub byte_offset: usize,
    pub storage_bytes: u8,
    pub bit_offset: u8,
    pub bit_width: u8,
    pub signed: bool,
}

/// A source-level binding for an addressable C data symbol imported with `@api`.
#[derive(Debug, Clone)]
pub struct ForeignGlobalInfo {
    pub symbol: String,
    pub ty: TypeKind,
}

/// Source-level signature for one trait method. Dynamic dispatch uses this to
/// retain concrete result types instead of fabricating an untagged `any` value.
#[derive(Debug, Clone)]
pub struct TraitMethodSignature {
    pub has_explicit_receiver: bool,
    /// `@associated`: no receiver at all (called as `T.method(...)`).
    pub associated: bool,
    pub generic_params: Vec<String>,
    pub params: Vec<TypeKind>,
    pub return_ty: TypeKind,
}

/// An attribute value retained in compiler-owned derive metadata.
///
/// This deliberately mirrors source-level attribute shapes without exposing the
/// parser AST as a public semantic contract.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeriveAttributeValue {
    String(String),
    Integer(u64),
    Identifier(String),
}

/// One positional or named attribute argument retained for a derived field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeriveAttributeArgument {
    Positional(DeriveAttributeValue),
    KeyValue {
        key: String,
        value: DeriveAttributeValue,
    },
}

/// An opaque source attribute attached to an aggregate field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeriveFieldAttribute {
    pub name: String,
    pub args: Vec<DeriveAttributeArgument>,
}

/// Ordered field information made available to compiler-backed derives.
#[derive(Debug, Clone)]
pub struct SerializationFieldMetadata {
    pub name: String,
    pub ty: TypeKind,
    /// Field type location, retained for derived-code diagnostics.
    pub span: Span,
    /// Explicit wire key requested by `@json(name="...")`, if any.
    pub json_name: Option<String>,
    /// All field attributes, including attributes unknown to the compiler.
    pub attributes: Vec<DeriveFieldAttribute>,
}

/// Stable, compiler-owned input for the JSON serialization derives.
///
/// Metadata records source declaration order and declared source types, but it
/// does not grant runtime reflection or synthesize an implementation by itself.
#[derive(Debug, Clone)]
pub struct SerializationDeriveMetadata {
    pub type_name: String,
    pub requested_traits: Vec<String>,
    pub generic_params: Vec<String>,
    pub is_union: bool,
    pub fields: Vec<SerializationFieldMetadata>,
}

#[derive(Debug, Clone)]
pub struct SemanticReport {
    /// An executable whose every callable has a source body: no QZI
    /// dependency adds code the compiler does not see (D-041 pad stripping).
    pub closed_program: bool,
    pub checked_string_abi: Option<CheckedStringAbi>,
    pub type_name_bindings: HashMap<String, ResolvedBinding>,
    pub errors: Vec<SemanticError>,
    pub warnings: Vec<SemanticWarning>,
    pub suggestions: Vec<SemanticSuggestion>,
    pub used_imports: Vec<String>,
    pub used_imports_map: HashMap<String, ImportInfo>,
    pub unused_imports: Vec<String>,
    pub annotated_exprs: Vec<ExprAnnotation>,
    /// Source statements with no normal successor after initialization checking.
    pub terminal_statements: std::collections::BTreeSet<(usize, usize)>,
    /// Checked enum discriminants keyed by exact source pattern spans.
    pub match_pattern_tags: HashMap<(usize, usize), usize>,
    /// Exact source spellings of declarations that have a resolved binding.
    pub binding_declarations: Vec<BindingDeclaration>,
    /// Exact import selectors resolved during declaration analysis.
    pub binding_imports: Vec<BindingImport>,
    pub annotated_program: AnnotatedProgram,
    pub symbol_table: SymbolTable,
    /// Compiler-derived callable signature ownership facts. These are the
    /// schema foundation for D-014; they are not QZI summaries yet.
    pub callable_ownership_summaries: Vec<CallableOwnershipSummary>,
    /// Compiler-derived direct and opaque call facts for ownership analysis.
    /// This is source evidence only, not a complete QZI effect certificate.
    pub callable_ownership_body_effects: Vec<CallableOwnershipBodyEffects>,
    /// Concrete source call graph, closed independently of bytecode mangling.
    /// Never grants a QZI ownership certificate or changes lexical loan rules.
    pub ownership_call_graph: Vec<OwnershipCallable>,
    /// Conservative source result parameter dependencies, in declaration slot order.
    /// These are lexical provenance facts, never artifact effect certificates.
    pub source_result_retention: std::collections::BTreeMap<String, std::collections::BTreeSet<usize>>,
    /// Actual enclosing impl binders, in receiver type-argument order.
    pub impl_generic_params: HashMap<String, Vec<String>>,
    /// Validated generic dense-container storage contracts, keyed by the
    /// canonical container type name.
    pub contiguous_element_contracts: HashMap<String, ContiguousElementContract>,
    pub constant_evaluations: Vec<ConstantEvaluation>,
    pub inline_candidates: Vec<InlineCandidate>,
    pub optimization_hints: OptimizationHints,
    pub dependency_graph: DependencyGraph,
    pub exhaustiveness_checks: usize,
    pub non_exhaustive_matches: Vec<MatchExhaustivenessIssue>,
    pub lazy_import_hints: Vec<LazyImportHint>,
    /// Functions that are defined and called, but not reachable from `main`.
    pub dead_functions: Vec<String>,
    /// Struct field layouts: struct name → ordered list of (field_name, field_type).
    pub struct_defs: HashMap<String, Vec<(String, TypeKind)>>,
    /// Struct total byte sizes: struct name → total byte size.
    pub struct_sizes: HashMap<String, usize>,
    /// Struct field byte offsets: struct name → vec of (field_name, byte_offset).
    pub struct_field_offsets: HashMap<String, Vec<(String, usize)>>,
    /// C bitfield metadata, keyed by aggregate and field name.
    pub bit_field_layouts: HashMap<String, HashMap<String, BitFieldLayout>>,
    /// Effective alignment of every aggregate.
    pub struct_alignments: HashMap<String, usize>,
    /// Trait implementations: type name → set of trait names explicitly implemented.
    pub trait_impls: HashMap<String, std::collections::HashSet<String>>,
    /// Method slot order per trait: trait name → ordered method names (index = vtable slot).
    pub trait_method_slots: HashMap<String, Vec<String>>,
    /// Declared method signatures per trait and method name.
    pub trait_method_signatures: HashMap<String, HashMap<String, TraitMethodSignature>>,
    /// Enum variant tags: enum name → variant name → discriminant index.
    pub enum_defs: HashMap<String, HashMap<String, usize>>,
    /// Enum payload declarations: enum name → (generic params, payload types
    /// indexed by discriminant). Drop glue destroys the active payload.
    pub enum_payloads: HashMap<String, (Vec<String>, Vec<Vec<TypeKind>>)>,
    /// Methods whose explicit `self` receiver is a shared reference.
    pub explicit_shared_receiver_methods: std::collections::HashSet<String>,
    /// Methods whose explicit `self` receiver is an exclusive reference.
    pub explicit_exclusive_receiver_methods: std::collections::HashSet<String>,
    /// Methods whose explicit `self` receiver consumes an owned value.
    pub consuming_receiver_methods: std::collections::HashSet<String>,
    /// Generic param names per struct: struct name → ordered generic param names.
    pub struct_generic_params: HashMap<String, Vec<String>>,
    /// Monomorphization requests: function name → list of concrete type args used at call sites.
    pub monomorphizations: Vec<MonomorphizationInfo>,
    /// Recorded internal-ABI value layouts per function, keyed by the internal
    /// function name and, for generic specializations, the canonical resolved
    /// type arguments (`name` or `name<arg1,arg2>`). Recorded during analysis
    /// so code generation can stop assuming one slot per value; the phase-1
    /// gates still reject non-single-slot signatures.
    pub fn_value_layouts: HashMap<String, crate::runtime_layout::FnValueLayout>,
    /// Type aliases: alias name → (generic_params, aliased TypeKind).
    pub type_aliases: std::collections::HashMap<String, (Vec<String>, TypeKind)>,
    /// Ordered parameter names per function (mangled or plain): used for named-arg resolution.
    pub fn_param_names: HashMap<String, Vec<String>>,
    /// Internal function name → stable C ABI symbol requested by @export.
    pub exported_symbols: HashMap<String, String>,
    /// Resolved Quazi binding name → native C data symbol and value type.
    pub foreign_globals: HashMap<String, ForeignGlobalInfo>,
    /// Struct names declared with `@repr(C)`.
    pub repr_c_structs: std::collections::HashSet<String>,
    /// `@repr(C) union` declarations (also present in `repr_c_structs`).
    pub repr_c_unions: std::collections::HashSet<String>,
    /// Aggregates whose final field is a C flexible array member.
    pub flexible_array_structs: std::collections::HashSet<String>,
    /// Ordered field metadata for structs requesting `Serialize` and/or
    /// `Deserialize`. Code generation consumes this in the serialization stage.
    pub serialization_derives: HashMap<String, SerializationDeriveMetadata>,
    /// Files whose top-level definitions were mangled with their module name.
    pub namespaced_paths: std::collections::HashSet<String>,
    /// Whether the entry point is `fn main(args: Array[str])`.
    pub main_takes_args: bool,
    /// Per source function item (keyed by its span), parameter slots whose
    /// value reaches a thread boundary; QZI interfaces carry them as
    /// `@thread_crossing(...)`. Spans identify same-named functions of
    /// different modules exactly.
    pub thread_crossing_items: std::collections::BTreeMap<(usize, usize), std::collections::BTreeSet<usize>>,
    /// Module-qualified functions declared with `@test`.
    pub test_functions: Vec<String>,
    /// Patterns naming a module constant (`LIMIT =>`), with the constant's
    /// symbol name: `resolve_compile_time_constants` rewrites them into
    /// literal patterns.
    pub const_patterns: Vec<(Span, String)>,
    /// Upper-case names in patterns that name a local binding (which shadows
    /// a constant or variant of that name): rewritten into bindings.
    pub variant_bindings: Vec<Span>,
    /// D-035 operators turned into calls: `a + b` on text becomes
    /// `__text_concat(a, b)`, and an operator on a type implementing
    /// `Add`/`Sub`/`Mul`/`Div`/`Rem` becomes `a.add(b)`.
    pub operator_calls: Vec<(Span, OperatorCall)>,
    /// `*r` that only names the referent of a reference in `(*r).field`,
    /// `(*r)[i]` or `(*r).method()`: such a place reads and writes through
    /// `r`, so `resolve_compile_time_constants` rewrites it to `r.field`.
    pub referent_places: Vec<Span>,
    /// `x as T` of an owned `x: T`: it is `x` itself, which the program then
    /// says before it is analyzed again.
    pub identity_casts: Vec<Span>,
    /// Character ranges belonging to dependencies, used by package-scoped code generation.
    pub library_char_ranges: Vec<std::ops::Range<usize>>,
}

/// Records a call to a generic function with concrete type arguments.
/// Used by codegen to create specialized function entries.
#[derive(Debug, Clone)]
pub struct MonomorphizationInfo {
    /// The original generic function name.
    pub fn_name: String,
    /// The concrete type arguments supplied at the call site.
    pub type_args: Vec<TypeKind>,
    /// The mangled name for the specialized copy (computed during typecheck).
    pub mangled_name: String,
}
