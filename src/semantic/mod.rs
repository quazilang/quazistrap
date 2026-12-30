// Quazi Programming Language
// Copyright (c) 2026 quazilang
// SPDX-License-Identifier: 0BSD

use std::collections::{BTreeSet, HashMap, HashSet};

use crate::parser::ast::*;
use crate::semantic::typecheck::substitute_type_kind;

pub mod types;
pub(crate) mod target_views;
pub use types::*;
mod binder_names;
mod borrow;
mod control_flow;
pub use control_flow::{
    OwnershipBranchCondition, OwnershipControlFlow, OwnershipDeferredFlow, OwnershipEvaluationKind,
    OwnershipExpressionResult,
    OwnershipFlowBlock, OwnershipFlowBlockId, OwnershipFlowEvent, OwnershipFlowScope,
    OwnershipFlowScopeId, OwnershipFlowScopeKind, OwnershipFlowTerminator, OwnershipIterationStage,
    OwnershipParameterEffects, OwnershipPlaceAccess, OwnershipPlaceUpdate, OwnershipReturnKind,
};
#[cfg(test)]
mod control_flow_tests;
pub(crate) mod declare;
mod declaration_types;
mod initialization;
#[cfg(test)]
mod initialization_tests;
use initialization::{
    InitializationCondition, InitializationLoop, join_initialization,
};
mod arithmetic;
mod array_lengths;
mod const_eval;
mod expected_types;
mod literal_inference;
pub use array_lengths::resolve_compile_time_constants;
pub(crate) use binder_names::separate_type_parameters;
#[cfg(test)]
mod arithmetic_tests;
use arithmetic::{ArithmeticFacts, ArithmeticOp};
mod power;
mod value_sites;
#[cfg(test)]
mod power_tests;
mod string_abi;
mod type_context;
mod type_visibility;
mod type_walk;
#[cfg(test)]
mod string_abi_tests;
use power::PowerFacts;
pub(crate) use power::power_result_type;

/// Runtime panic declaration selected for semantic test programs.
#[cfg(test)]
const TEST_RUNTIME_PANIC: &str = "fn halt(msg: str, file: str, line: usize, ...args: str) void {}";

/// Analyze `body` after a runtime panic named `halt`, as the loader would
/// select it from the prelude.
#[cfg(test)]
fn analyze_with_runtime_panic(body: &str) -> SemanticReport {
    use crate::{lexer::Lexer, parser::Parser};
    let source = format!("{TEST_RUNTIME_PANIC}\n{body}");
    let program = Parser::new(Lexer::new(&source).tokenize()).parse().unwrap();
    let mut analyzer = Analyzer::new();
    analyzer.set_source_files(vec![SourceFile {
        path: "runtime-panic.qz".into(),
        module_name: None,
        implicit_prelude: false,
        runtime_string: None,
        runtime_panic: Some("halt".into()),
        type_imports: Vec::new(),
        start: 0,
        end: source.chars().count(),
        line_start: 1,
    }]);
    analyzer.analyze_program(&program)
}
mod optimize;
mod ownership;
mod places;
#[cfg(test)]
mod places_tests;
mod retention;
#[cfg(test)]
mod retention_memory_tests;
pub(crate) mod typecheck;
mod unused;

// Private internal types used across sub-modules via `use super::*;`

#[derive(Debug, Clone, Default)]
pub(super) struct ExprEval {
    pub(super) ty: Option<TypeKind>,
    pub(super) const_value: Option<ConstValue>,
}

#[derive(Debug, Clone)]
pub(super) struct EnumInfo {
    pub(super) variants: HashMap<String, usize>, // variant → arity (payload count)
    pub(super) variant_fields: HashMap<String, Vec<TypeKind>>, // variant → field types
    pub(super) order: Vec<String>,               // declaration order → discriminant index
}

#[derive(Debug, Clone)]
pub(super) enum MatchArmKindInfo {
    Wildcard,
    Variant {
        enum_name: Option<String>,
        variant: String,
        payload: PayloadCoverage,
    },
}

/// What a variant arm's payload patterns cover, for exhaustiveness.
#[derive(Debug, Clone)]
pub(super) enum PayloadCoverage {
    /// Every payload pattern is irrefutable (binding, `_`, struct).
    Full,
    /// One payload position holds a variant pattern of enum `enum_name`; the
    /// other positions are irrefutable.
    Nested {
        position: usize,
        enum_name: String,
        arm: Box<MatchArmInfo>,
    },
    /// A literal, or refutable patterns in several positions: covers only
    /// some values.
    Refutable,
}

#[derive(Debug, Clone)]
pub(super) struct MatchArmInfo {
    pub(super) span: Span,
    pub(super) kind: MatchArmKindInfo,
    pub(super) has_guard: bool,
}

#[derive(Debug, Clone)]
pub(super) struct MatchCandidate {
    pub(super) span: Span,
    pub(super) scrutinee_ty: Option<TypeKind>,
    pub(super) arms: Vec<MatchArmInfo>,
}

/// A trait impl's declared target and the binders it introduces
/// (`impl Run for W[T]`: `T`; `impl Run for W[i64]`: none). The binders
/// follow the impl declaration rule (`impl_parameters_for_target`) and are
/// fixed once every type is declared: the scope of a site that asks whether
/// the impl covers a type (a local `const K`, a user `struct R`) must not
/// turn a concrete argument into a binder or a binder into a concrete type.
#[derive(Debug, Clone)]
pub(super) struct ImplTarget {
    pub(super) ty: TypeKind,
    pub(super) binders: Vec<String>,
}

pub struct Analyzer {
    pub(super) scopes: Vec<HashMap<String, Symbol>>,
    checked_string_abi: Option<CheckedStringAbi>,
    /// Declaration of the loader-selected prelude `panic`, whose calls use the
    /// hidden location ABI. Never inferred from a function's spelling.
    runtime_panic_span: Option<Span>,
    /// Registered name of that declaration, the target of language panics.
    runtime_panic_name: Option<String>,
    type_name_bindings: HashMap<String, ResolvedBinding>,
    source_type_contexts: type_context::SourceTypeContexts,
    pending_type_imports: Vec<(String, String, Option<Span>, Option<Span>, Span)>,
    display_requirements: Vec<(String, Span, TypeKind)>,
    display_requirement_bytes: usize,
    pub(super) finished_scopes: Vec<Vec<(String, Symbol)>>,
    pub(super) errors: Vec<SemanticError>,
    /// Owners moved on the `break` and `continue` paths of the loops being
    /// borrow-checked, innermost last (D-038 item 9).
    bc_loop_exits: Vec<borrow::LoopExits>,
    /// Release points of the statements being borrow-checked, innermost
    /// last (`borrow::ReleasePoints`).
    bc_release_points: Vec<borrow::ReleasePoints>,
    /// Spans of the places used where they are, not copied out
    /// (`bc_note_lent_place`).
    bc_lent_places: HashSet<(usize, usize)>,
    /// `(top_expr_span, live_after)` for the currently checked statement in
    /// enclosing blocks (plans C20di, C20dm, C20dn).
    bc_stmt_liveness: Vec<(Option<Span>, BTreeSet<String>)>,
    /// What the statement being checked stored: the root a stored view
    /// borrows, and the variable that holds it now.
    bc_stored_loans: BTreeSet<borrow::StoredLoan>,
    alias_resolution_errors: std::cell::RefCell<std::collections::BTreeMap<String, Span>>,
    pub(super) symbolic_specialization_names: HashSet<String>,
    concrete_specialization_ids: BTreeSet<OwnershipCallableId>,
    pub(super) warnings: Vec<SemanticWarning>,
    pub(super) suggestions: Vec<SemanticSuggestion>,
    pub(super) used_import_paths: BTreeSet<String>,
    /// Source spans of `pub import` items: their bindings are re-exports.
    pub(super) pub_import_spans: Vec<Span>,
    pub(super) unused_import_paths: BTreeSet<String>,
    pub(super) annotated_exprs: Vec<ExprAnnotation>,
    pub(super) binding_declarations: Vec<BindingDeclaration>,
    pub(super) binding_imports: Vec<BindingImport>,
    pub(super) constant_evaluations: Vec<ConstantEvaluation>,
    /// Literal-only integer expressions whose exact value no integer type
    /// holds, unless a larger expression around them has a value that fits.
    pub(super) wide_constants: Vec<(Span, Option<i128>)>,
    /// Shifts of literals typed only by other literals beside them (`1 << n`
    /// of `(1 << n) | 0xFFFF0000`): they still take the type of a value.
    pub(super) untyped_shifts: HashSet<(usize, usize)>,
    /// Module constants whose initializer needs compile-time evaluation of
    /// function calls (D-032), evaluated after function bodies are checked.
    pub(super) deferred_module_constants: Vec<const_eval::DeferredConstant>,
    /// Functions run by compile-time evaluation of module constants: used,
    /// although no runtime code may call them.
    pub(super) compile_time_functions: BTreeSet<String>,
    pub(super) inline_candidates: Vec<InlineCandidate>,
    pub(super) enums: HashMap<String, EnumInfo>,
    pub(super) match_candidates: Vec<MatchCandidate>,
    pub(super) non_exhaustive_matches: Vec<MatchExhaustivenessIssue>,
    pub(super) exhaustiveness_checks: usize,
    pub(super) dependency_edges: BTreeSet<(DependencyKind, String, String)>,
    /// Call-only adjacency index maintained with `dependency_edges`.
    pub(super) call_dependencies: HashMap<String, BTreeSet<String>>,
    /// Conservative source result dependencies in declared parameter slot order.
    pub(super) result_retention: std::collections::BTreeMap<String, BTreeSet<usize>>,
    /// Narrower result dependencies of concrete generic specializations, whose
    /// trait-bound calls resolve to concrete implementations (plan C20cg).
    /// Each is a subset of its template's `result_retention` entry.
    pub(super) specialized_result_retention:
        std::collections::BTreeMap<types::OwnershipCallableId, BTreeSet<usize>>,
    pub(super) fresh_result_intrinsics: HashSet<String>,
    retention_intrinsics: HashMap<String, retention::RetentionIntrinsic>,
    /// Declared intrinsics whose call only reads its arguments and returns a
    /// fresh value (`control_flow::pure_value_intrinsic`), by canonical name.
    pure_value_intrinsics: HashSet<String>,
    /// Last type-check annotation per source span; stable through ownership passes.
    pub(super) retention_annotation_index: HashMap<(usize, usize), usize>,
    /// Source-body call facts for the conservative ownership shortcut. Unlike
    /// `call_dependencies`, this records indirect and opaque calls explicitly.
    pub(super) source_call_effects: HashMap<String, Vec<OwnershipCallEffect>>,
    /// The `fn` types of `OwnershipCallEffect::Indirect` calls.
    pub(super) indirect_call_types: Vec<TypeKind>,
    /// The `(trait_name, method)` pairs of `OwnershipCallEffect::Dynamic` calls.
    pub(super) dynamic_call_sites: Vec<(String, String)>,
    /// Method calls recorded as opaque while their target is unresolved:
    /// (caller, index in its effects, call span). D-031 resolves statically
    /// dispatched ones to direct effects once bodies are checked.
    pub(super) method_call_effects: Vec<(String, usize, Span)>,
    /// Method or module-path calls whose arguments are all inert literals,
    /// with whether the receiver is one too (plan C20f).
    pub(super) inert_method_calls: HashMap<(usize, usize), bool>,
    /// Method-path calls with some non-inert argument: which positional
    /// arguments are literals, and whether named arguments are present
    /// (`io.println("{b.len()}")`, `is_inert_format_call`).
    pub(super) format_method_calls: HashMap<(usize, usize), (Vec<bool>, bool)>,
    /// Calls whose effect becomes `Inert` when no argument (nor the
    /// receiver) can hold a reference or view by its checked type and the
    /// result is a plain scalar (plan C20f): caller, effect index, call
    /// span, argument spans.
    /// The receiver span is kept apart: a module or type path has none. The
    /// last field names the function a type path call (`Array.new()`)
    /// reaches when the checker left it unresolved.
    pub(super) typed_inert_candidates: Vec<(String, usize, Span, Option<Span>, Vec<Span>, Option<String>)>,
    /// The candidates found inert (caller, effect index). The effect keeps
    /// its call edge; only the verification fixed point treats it as inert.
    pub(super) typed_inert_calls: HashSet<(String, usize)>,
    ownership_call_sites:
        HashMap<String, std::collections::BTreeMap<(usize, usize), ownership::SourceOwnershipCall>>,
    /// Places written by assignments, compound assignments and increments,
    /// keyed by caller and target span; consumed by the source flow graph.
    pub(super) ownership_target_places:
        HashMap<String, std::collections::BTreeMap<(usize, usize), OwnershipArgumentValue>>,
    /// Places handed out by `ret` values (by value or borrowed), per caller.
    pub(super) ownership_return_places: HashMap<String, places::ReturnFacts>,
    /// Outer places each closure captures (moved or copied), per caller.
    pub(super) ownership_capture_places: HashMap<String, places::CaptureFacts>,
    /// Calls whose result a `ret` hands out directly, per caller.
    pub(super) ownership_returned_calls: HashMap<String, places::ReturnedCalls>,
    /// Places read as values (maximal projections), keyed by caller and span.
    pub(super) ownership_read_places:
        HashMap<String, std::collections::BTreeMap<(usize, usize), OwnershipArgumentValue>>,
    pub(super) called_functions: BTreeSet<String>,
    pub(super) call_counts: HashMap<String, usize>,
    pub(super) current_function: Vec<String>,
    /// Nearest callable return type; closures replace the surrounding context.
    pub(super) current_return_type: Option<TypeKind>,
    /// Generic parameters of the function currently being type-checked.
    pub(super) current_generic_params: Vec<Vec<String>>,
    pub(super) math_optimizations: Vec<MathOptimization>,
    pub(super) lazy_import_accesses: HashMap<String, BTreeSet<String>>,
    pub(super) lazy_import_hints: Vec<LazyImportHint>,
    /// Functions not reachable from `main` via the call graph.
    pub(super) unreachable_functions: BTreeSet<String>,
    /// Nesting depth of `unsafe` blocks/functions (0 = safe context).
    pub(super) unsafe_depth: usize,
    /// Functions with an `unsafe` block, and the types out of whose numbers
    /// one of them may make a text (`bc_collect_text_makers`).
    pub(super) unsafe_bodies: HashSet<String>,
    pub(super) text_made_from: HashSet<String>,
    /// Nesting depth of loops (0 = outside any loop).
    pub(super) loop_depth: usize,
    initialization_loops: Vec<InitializationLoop>,
    initialization_condition: Option<(Span, InitializationCondition)>,
    initialization_reachable: bool,
    terminal_statements: BTreeSet<(usize, usize)>,
    match_pattern_tags: HashMap<(usize, usize), usize>,
    /// Spans of string literals in a format call's template position (D-020).
    format_template_literals: std::collections::HashSet<(usize, usize)>,
    /// Nesting depth of trait definitions (0 = outside any trait).
    /// `any` in trait method signatures is exempt from W05.
    pub(super) trait_depth: usize,
    /// Character-index ranges in the merged source that belong to library files.
    /// Diagnostics whose span falls inside these ranges are suppressed.
    pub(super) library_char_ranges: Vec<std::ops::Range<usize>>,
    /// Per-file source map for merged sources.
    pub(super) source_files: Vec<SourceFile>,
    /// Function items whose `@ignore` attributes also cover the parameters
    /// and locals declared in them (unused-variable warnings).
    pub(super) warning_ignore_regions: Vec<(Span, Vec<String>)>,
    /// Files whose top-level definitions are mangled with their module name.
    /// Populated from LoadResult; empty when analyzing raw source without a loader.
    pub(super) namespaced_paths: std::collections::HashSet<String>,
    /// Verified ownership records of QZI dependency callables by name.
    pub(super) certified_effects: crate::bytecode::CertifiedEffects,
    /// Loans taken for arguments of calls into QZI functions whose artifact
    /// has no ownership certificate (D-031): the dependency they name, for a
    /// rebuild hint on borrow errors.
    pub(super) uncertified_loans: HashMap<(usize, usize), String>,
    /// Per source callable, `(target, source)` parameter slots: the body
    /// stores a view derived from parameter `source` through parameter
    /// `target` (`h.push(o.as_str())` with `h: &Array[str]!, o: &String`).
    /// Callers apply it to their arguments; computed to a fixed point by
    /// `run_borrow_check_pass`.
    pub(super) param_view_stores: HashMap<String, BTreeSet<(usize, usize)>>,
    /// Per function, the parameter slots whose exclusive capability (a `&T!`
    /// parameter or a `&T!` field reached through one, `self.r`) is kept by
    /// a holder the function returns or stores (D-037 stage 2b). Callers
    /// keep those arguments' roots exclusively borrowed while the result or
    /// the store target lives. Same fixed point as `param_view_stores`.
    pub(super) param_exclusive_captures: HashMap<String, BTreeSet<usize>>,
    /// Per function, the parameter slots whose value reaches a thread
    /// boundary (a `Transfer`-bounded call such as `thread.spawn`): callers
    /// may not pass values holding borrows there (D-036, D-038 item 1). Same
    /// fixed point as `param_view_stores`.
    pub(super) param_thread_crossings: HashMap<String, BTreeSet<usize>>,
    /// Function names that live in library (dependency) files.
    /// Set once from LoadResult; not reset between analyses.
    pub(super) library_fn_names: std::collections::HashSet<String>,
    /// Symbols declared by library files that are not part of the parsed user program.
    /// Used by tooling paths such as the LSP, where open-buffer analysis should not
    /// merge dependency source and shift user spans.
    pub(super) library_symbols: Vec<(String, Symbol)>,
    /// Function names explicitly imported by leaf name → full import path.
    /// Empty string value = wildcard import (no conflict detection).
    /// Reset at the start of each analysis; populated during the declare pass.
    pub(super) explicitly_imported_fns: std::collections::HashMap<String, String>,
    /// Struct field layouts: struct name → ordered list of (field_name, field_type).
    pub(super) struct_defs: HashMap<String, Vec<(String, TypeKind)>>,
    /// Fields declared immutable in their aggregate definition. This is kept
    /// separately from layout because type-directed projection checks need the
    /// declaration capability without changing code-generation field records.
    pub(super) struct_const_fields: HashMap<String, std::collections::HashSet<String>>,
    pub(super) struct_field_bit_widths: HashMap<String, Vec<(String, Option<u8>)>>,
    /// Generic params per struct: struct name → ordered generic param names.
    pub(super) struct_generic_params: HashMap<String, Vec<String>>,
    /// Structs explicitly requesting the target C memory layout.
    pub(super) repr_c_structs: std::collections::HashSet<String>,
    /// Types declared `@thread_local` (D-036): never transferable, nor is
    /// anything containing them.
    pub(super) thread_local_types: std::collections::HashSet<String>,
    pub(super) repr_c_unions: std::collections::HashSet<String>,
    pub(super) repr_c_packed: std::collections::HashSet<String>,
    pub(super) repr_c_alignments: HashMap<String, usize>,
    pub(super) flexible_array_structs: std::collections::HashSet<String>,
    /// Derived traits: struct name → list of trait names from @derive.
    pub(super) derived_traits: HashMap<String, Vec<String>>,
    /// Serialization-specific derive input retained in declaration order.
    pub(super) serialization_derives: HashMap<String, SerializationDeriveMetadata>,
    /// Trait implementations: type name → set of trait names explicitly implemented via `impl Trait for Type`.
    pub(super) trait_impls: HashMap<String, std::collections::HashSet<String>>,
    /// Impls of generic traits: (type name, impl target, trait type).
    pub(super) generic_trait_impls: Vec<(String, ImplTarget, TypeKind)>,
    /// Each trait impl's target by (type base name, trait name; the short
    /// name too): `impl Run for W[i64]` covers only `W[i64]` (C20fe).
    pub(super) trait_impl_targets: HashMap<(String, String), Vec<ImplTarget>>,
    /// Trait bounds of generic parameters (`fn f[K: Hash]`, `struct Map[K: Eq]`):
    /// function or struct name -> (parameter, trait).
    pub(super) generic_bounds: HashMap<String, Vec<(String, String)>>,
    /// Set while a call argument is checked against its parameter: only
    /// there may `&Concrete` become `&dyn Trait` (the trait object block
    /// lives until the end of the full expression).
    pub(super) checking_call_argument: bool,
    pub(super) allowing_variadic_buffer_binding: bool,
    /// Arguments converted from `&Concrete` to `&dyn Trait` whose call has
    /// not finished checking yet.
    pub(super) borrowed_dyn_arguments: Vec<Span>,
    /// Exclusive references checked where a shared one is expected
    /// (`&r!` passed as `&RW`): closure capture checks (C20ef).
    pub(super) shared_reference_arguments: HashSet<(usize, usize)>,
    /// Generic functions that build a trait object from a value of one of
    /// their type parameters: function → (parameter, trait). Each concrete
    /// specialization needs that type's vtable methods.
    pub(super) generic_dyn_vtables: HashMap<String, BTreeSet<(String, String)>>,
    /// Functions named as values (`const f = helper;`, `apply(helper)`):
    /// the possible targets of calls through `fn` values in a closed program.
    /// Callees named in direct calls may be included too (a superset).
    pub(super) address_taken_functions: BTreeSet<String>,
    /// Where a named function is used as a `fn` value, and which one.
    pub(super) function_value_uses: Vec<(Span, String)>,
    /// Closure literals: their type, and the source callable whose body
    /// creates them (its summary includes the closure body's effects). A call
    /// through a `fn` value of such a type may run that closure body.
    pub(super) closure_values: Vec<ownership::ClosureValue>,
    /// Methods called on bounded parameters: function -> (parameter, method).
    pub(super) bound_method_calls: HashMap<String, Vec<(String, String)>>,
    /// Spans of bounded calls whose trait method takes `self` by value; the
    /// ownership pass treats them as consuming the receiver.
    pub(super) consuming_bound_calls: std::collections::HashSet<(usize, usize)>,
    /// Spans of every call resolved through a trait bound. Each impl body is
    /// checked on its own, so such a result can only retain its receiver and
    /// arguments, never an unverified source.
    pub(super) bounded_trait_calls: std::collections::HashSet<(usize, usize)>,
    /// Spans of bounded calls whose trait method takes `self: &Self!`: the
    /// borrow pass rejects them while the receiver is borrowed.
    pub(super) exclusive_bound_calls: std::collections::HashSet<(usize, usize)>,
    /// Spans of `T.method(...)` calls to `@associated` trait methods. Their
    /// implementations may not retain arguments in their results, so these
    /// results are fresh owners.
    pub(super) associated_trait_calls: std::collections::HashSet<(usize, usize)>,
    /// Implementations of `@associated` trait methods: (type, method, span).
    pub(super) associated_impl_methods: Vec<(String, String, Span, TypeKind)>,
    /// Specializations whose bounds were already checked (diagnostics once).
    pub(super) bound_checked_monos: HashSet<String>,
    /// Generic parameters in scope where an expression was annotated: its
    /// type may name them, and a global type of the same spelling differs.
    pub(super) annotation_binders: HashMap<(usize, usize), Vec<String>>,
    /// Method slot order per trait: trait name → ordered method names (index = vtable slot).
    pub(super) trait_method_slots: HashMap<String, Vec<String>>,
    /// Declared signatures used to type-check dynamic trait dispatch.
    pub(super) trait_method_signatures: HashMap<String, HashMap<String, TraitMethodSignature>>,
    /// When type-checking an impl method, this holds the mangled name (e.g. "Counter.get")
    /// so that dependency edges use the mangled name rather than the bare method name.
    pub(super) current_fn_name_override: Option<String>,
    /// Module path of the function whose body is currently being type-checked.
    /// `None` for entry-file functions that keep their bare names.
    pub(super) current_module_path: Option<String>,
    /// Monomorphization requests recorded during type checking.
    pub(super) monomorphizations: Vec<MonomorphizationInfo>,
    /// Recorded internal-ABI value layouts per function (see the matching
    /// `SemanticReport` field).
    pub(super) fn_value_layouts: HashMap<String, crate::runtime_layout::FnValueLayout>,
    specialization_identities: HashMap<String, OwnershipCallableId>,
    impl_generic_params: HashMap<String, Vec<String>>,
    /// The impl target (`P[f64, V]`) of each inherent or trait method, by
    /// mangled name: a specialization's type arguments are the target's,
    /// then the method's own.
    pub(super) method_impl_targets: HashMap<String, TypeKind>,
    /// Expected expression types supplied by surrounding annotations/returns.
    /// The innermost entry provides generic constructor context such as
    /// `var values: Array[i32] = Array.new()`.
    contextual_expected_types: expected_types::ExpectedTypes,
    /// The expected type of a `match`/`if` expression checked in context,
    /// by its span: each arm is checked against it (`if c { None } else
    /// { Some(n) }` for `Option[i32]`).
    pub(super) match_expected_types: HashMap<(usize, usize), TypeKind>,
    /// The source span of each hidden `qo` argument bound before a spawn
    /// (`parse_qo`), by name: errors about the hidden reference are shown
    /// on the argument as written.
    pub(super) qo_argument_spans: HashMap<String, Span>,
    /// Hidden `qo` arguments of a generic call with a closure literal
    /// argument, checked ahead of their `match` to infer the call's type
    /// parameters (`prepare_qo_arguments`), by span: the evaluation of the
    /// others, and the expected type of each closure.
    pub(super) qo_prechecked_arguments: HashMap<(usize, usize), ExprEval>,
    pub(super) qo_closure_arguments: HashMap<(usize, usize), Option<TypeKind>>,
    /// Type aliases: alias name → (generic_params, aliased TypeKind).
    pub(super) type_aliases: std::collections::HashMap<String, (Vec<String>, TypeKind)>,
    /// Ordered parameter names per function: fn name (or mangled) → param names (excl. self).
    pub(super) fn_param_names: HashMap<String, Vec<String>>,
    /// Canonical functions with a real source body. Only these may use the
    /// signature-directed direct-call capability slice; QZI declarations stay
    /// opaque until ownership summaries are verified.
    pub(super) source_function_symbols: std::collections::HashSet<String>,
    /// Internal lookup of compiler-derived signatures used by the existing
    /// source-only direct-call borrow rule.
    pub(super) ownership_signature_index: HashMap<String, CallableOwnershipSummary>,
    /// Impl methods whose first parameter is explicitly a shared `self: &T`
    /// receiver. Kept separately because `fn_param_names` intentionally omits
    /// `self` for named-argument indexing.
    pub(super) explicit_shared_receiver_methods: std::collections::HashSet<String>,
    /// Inherent methods declared without `pub` (D-042): mangled name ->
    /// declaration span. They are visible only in their own file.
    pub(super) private_inherent_methods: HashMap<String, Span>,
    /// Impl methods whose first parameter is explicitly an exclusive `self: &T!`
    /// receiver. This is separate from shared receivers so call-site loans use
    /// the capability declared by the method.
    pub(super) explicit_exclusive_receiver_methods: std::collections::HashSet<String>,
    /// Impl methods whose first parameter is an explicit owned `self: T` receiver.
    pub(super) consuming_receiver_methods: std::collections::HashSet<String>,
    /// Generic aggregates whose source destructor is a storage-release hook
    /// and whose element cleanup is synthesized by code generation. This is
    /// the canonical semantic contract for generic dense storage.
    pub(super) contiguous_element_contracts: HashMap<String, ContiguousElementContract>,
    /// Generic source reads to validate after concrete specialization closure.
    pending_contiguous_value_reads: Vec<(String, Span, TypeKind)>,
    /// The concrete type arguments of the generic body the borrow checker
    /// is rechecking for one specialization (plan C20bx); empty otherwise.
    /// Type resolution substitutes them for the template's parameters.
    borrow_specialization: HashMap<String, TypeKind>,
    /// `is_closed_program` keyed by the sizes of the callable tables.
    closed_program_cache: std::cell::Cell<Option<((usize, usize), bool)>>,
    /// `closed_function_value_targets` answers (see `ClosedTargetsKey`).
    closed_targets_cache: std::cell::RefCell<HashMap<ownership::ClosedTargetsKey, Option<ownership::ClosedTargets>>>,
    arithmetic: ArithmeticFacts,
    power: PowerFacts,
    values: value_sites::ValueFacts,
    /// The place currently being typed for replacement, not a value read.
    place_write_target_span: Option<(usize, usize)>,
    /// Position of the latest annotation of each span in `annotated_exprs`
    /// (`Analyzer::latest_annotation`), extended lazily as annotations are
    /// pushed; a lookup by span was a linear scan of the whole program's
    /// annotations.
    annotation_positions: std::cell::RefCell<(usize, HashMap<(usize, usize), usize>)>,
    /// The dereference that is a call's callee (`(*r)()`), being checked.
    deref_callee_span: Option<(usize, usize)>,
    /// A `match` statement being checked: its value is discarded.
    discarded_match_span: Option<(usize, usize)>,
    /// Internal function name → stable native symbol requested by @export.
    pub(super) exported_symbols: HashMap<String, String>,
    /// Resolved Quazi binding name → imported C data symbol metadata.
    pub(super) foreign_globals: HashMap<String, ForeignGlobalInfo>,
    /// Whether the entry point is `fn main(args: Array[str])`.
    pub(super) main_takes_args: bool,
    pub(super) test_functions: Vec<String>,
    pub(super) const_patterns: Vec<(Span, String)>,
    pub(super) variant_bindings: Vec<Span>,
    pub(super) operator_calls: Vec<(Span, OperatorCall)>,
    pub(super) referent_places: Vec<Span>,
    /// Casts of an owned value to its own type (`SemanticReport::identity_casts`).
    pub(super) identity_casts: Vec<Span>,
    scrutinee_origins: std::cell::RefCell<borrow::ScrutineeOrigins>,
    /// A specialization outgrew the type nesting limit: the calls that made
    /// it build new types without end, so their closure stops there (a
    /// function calling itself for two of them went on for minutes).
    unbounded_specializations: bool,
    /// Each `*r` that is the object of a field, element or method access.
    accessed_referents: HashSet<(usize, usize)>,
    /// Nesting of format placeholder expressions (`"{a + b}"`), which code
    /// generation expands from the literal: operators there are not lowered.
    pub(super) format_placeholder_depth: usize,
    /// Expressions that were checked but got no type.
    pub(super) untyped_exprs: Vec<Span>,
}

pub(super) fn unwrap_type(ty: &Type) -> TypeKind {
    ty.node.clone()
}

/// Attribute names as symbols record them. `@ignore(category, ...)` keeps
/// its categories as `ignore(category)` entries, so only a bare `@ignore`
/// silences every warning.
pub(super) fn extract_attribute_names(attributes: &[Attribute]) -> Vec<String> {
    let mut names = Vec::with_capacity(attributes.len());
    for attribute in attributes {
        let categories: Vec<String> = if attribute.name == "ignore" {
            attribute
                .args
                .iter()
                .filter_map(|arg| match arg {
                    AttrArg::Positional(AttrVal::Ident(name) | AttrVal::Str(name)) => {
                        Some(format!("ignore({name})"))
                    }
                    _ => None,
                })
                .collect()
        } else {
            Vec::new()
        };
        if categories.is_empty() {
            names.push(attribute.name.clone());
        } else {
            names.extend(categories);
        }
    }
    names
}

fn resolve_layout_alias(
    ty: &TypeKind,
    aliases: &std::collections::HashMap<String, (Vec<String>, TypeKind)>,
) -> TypeKind {
    if let TypeKind::Named { name, type_args } = ty
        && type_args.is_empty()
        && let Some((params, target)) = aliases.get(name)
        && params.is_empty()
    {
        return resolve_layout_alias(target, aliases);
    }
    ty.clone()
}

fn ffi_type_size_align(
    ty: &TypeKind,
    aliases: &std::collections::HashMap<String, (Vec<String>, TypeKind)>,
) -> (usize, usize) {
    match resolve_layout_alias(ty, aliases) {
        TypeKind::Int8 | TypeKind::Uint8 | TypeKind::Bool => (1, 1),
        TypeKind::Int16 | TypeKind::Uint16 => (2, 2),
        TypeKind::Int32 | TypeKind::Uint32 | TypeKind::Float32 => (4, 4),
        TypeKind::Int64
        | TypeKind::Uint64
        | TypeKind::Isize
        | TypeKind::Usize
        | TypeKind::Float64
        | TypeKind::RawPtr { .. } => (8, 8),
        TypeKind::Array { elem_ty, len } => {
            let (size, align) = ffi_type_size_align(&elem_ty.node, aliases);
            (size.saturating_mul(len as usize), align)
        }
        TypeKind::FlexibleArray { elem_ty } => {
            let (_, align) = ffi_type_size_align(&elem_ty.node, aliases);
            (0, align)
        }
        _ => (8, 8),
    }
}

#[derive(Default)]
struct AggregateLayout {
    size: usize,
    align: usize,
    offsets: Vec<(String, usize)>,
    bit_fields: HashMap<String, BitFieldLayout>,
}

fn ffi_aggregate_layout(
    fields: &[(String, TypeKind)],
    bit_widths: &[(String, Option<u8>)],
    aliases: &std::collections::HashMap<String, (Vec<String>, TypeKind)>,
    is_union: bool,
    packed: bool,
    explicit_align: Option<usize>,
) -> AggregateLayout {
    let mut offset = 0usize;
    let mut struct_align = 1usize;
    let mut offsets = Vec::with_capacity(fields.len());
    let mut bit_fields = HashMap::new();
    let mut active_bits: Option<(usize, usize, u8)> = None;
    let mut union_size = 0usize;
    for ((name, ty), (_, bit_width)) in fields.iter().zip(bit_widths) {
        let (size, align) = ffi_type_size_align(ty, aliases);
        let field_align = if packed { 1 } else { align };
        struct_align = struct_align.max(field_align);
        if let Some(width) = bit_width {
            let signed = matches!(
                resolve_layout_alias(ty, aliases),
                TypeKind::Int8
                    | TypeKind::Int16
                    | TypeKind::Int32
                    | TypeKind::Int64
                    | TypeKind::Isize
            );
            let (byte_offset, bit_offset) = if is_union {
                union_size = union_size.max(size);
                (0, 0)
            } else if let Some((unit_offset, unit_size, used)) = active_bits
                && unit_size == size
                && usize::from(used) + usize::from(*width) <= size * 8
            {
                active_bits = Some((unit_offset, unit_size, used + *width));
                (unit_offset, used)
            } else {
                offset = align_up(offset, field_align);
                let unit_offset = offset;
                offset += size;
                active_bits = Some((unit_offset, size, *width));
                (unit_offset, 0)
            };
            offsets.push((name.clone(), byte_offset));
            bit_fields.insert(
                name.clone(),
                BitFieldLayout {
                    byte_offset,
                    storage_bytes: size as u8,
                    bit_offset,
                    bit_width: *width,
                    signed,
                },
            );
        } else {
            active_bits = None;
            if is_union {
                offsets.push((name.clone(), 0));
                union_size = union_size.max(size);
            } else {
                offset = align_up(offset, field_align);
                offsets.push((name.clone(), offset));
                offset += size;
            }
        }
    }
    struct_align = struct_align.max(explicit_align.unwrap_or(1));
    let raw_size = if is_union { union_size } else { offset };
    AggregateLayout {
        size: align_up(raw_size, struct_align),
        align: struct_align,
        offsets,
        bit_fields,
    }
}

fn align_up(value: usize, align: usize) -> usize {
    (value + align - 1) & !(align - 1)
}

/// Returns `true` if the item should be included on this host based on @cfg attributes.
pub fn item_should_include(attributes: &[Attribute]) -> bool {
    #[cfg(target_os = "windows")]
    let host_abi = "win64";
    #[cfg(not(target_os = "windows"))]
    let host_abi = "sysv";
    item_should_include_for(
        attributes,
        std::env::consts::OS,
        std::env::consts::ARCH,
        host_abi,
    )
}

/// The `target_family` of an OS: `unix` (Linux, NetBSD) or `windows`.
pub fn target_family(target_os: &str) -> Option<&'static str> {
    match target_os {
        "linux" | "netbsd" => Some("unix"),
        "windows" => Some("windows"),
        _ => None,
    }
}

/// Returns `true` if the item should be included for an explicit compilation target.
pub fn item_should_include_for(
    attributes: &[Attribute],
    target_os: &str,
    target_arch: &str,
    target_abi: &str,
) -> bool {
    use crate::parser::ast::{AttrArg, AttrVal};
    for attr in attributes {
        if attr.name == "cfg" {
            let mut matched = true;
            for arg in &attr.args {
                match arg {
                    AttrArg::KeyValue(key, AttrVal::Str(val)) if key == "target_os" => {
                        if val.as_str() != target_os {
                            matched = false;
                        }
                    }
                    AttrArg::KeyValue(key, AttrVal::Str(val)) if key == "target_arch" => {
                        if val.as_str() != target_arch {
                            matched = false;
                        }
                    }
                    AttrArg::KeyValue(key, AttrVal::Str(val)) if key == "target_abi" => {
                        if val.as_str() != target_abi {
                            matched = false;
                        }
                    }
                    AttrArg::KeyValue(key, AttrVal::Str(val)) if key == "target_family" => {
                        if Some(val.as_str()) != target_family(target_os) {
                            matched = false;
                        }
                    }
                    _ => {}
                }
            }
            if !matched {
                return false;
            }
        }
    }
    true
}

/// Synthetic attribute on a function whose `@cfg` attribute or `@cfg`
/// blocks were resolved for one target by [`strip_cfg_for`].
pub const CFG_SELECTED_ATTRIBUTE: &str = "__cfg_selected";

/// Whether a block (at any depth) contains an `@cfg` block.
fn block_has_cfg(block: &Block) -> bool {
    block.stmts.iter().any(|stmt| match &stmt.node {
        StmtKind::CfgBlock { .. } => true,
        StmtKind::If {
            then_block,
            else_if,
            else_block,
            ..
        } => {
            block_has_cfg(then_block)
                || else_if.iter().any(|(_, block)| block_has_cfg(block))
                || else_block.as_ref().is_some_and(block_has_cfg)
        }
        StmtKind::For { body, .. } | StmtKind::UnsafeBlock { body } => block_has_cfg(body),
        _ => false,
    })
}

/// Strip @cfg-disabled items and CfgBlock statements from a Program before analysis.
/// Called once after loading; all subsequent passes see the clean AST.
pub fn strip_cfg(program: &Program) -> Program {
    #[cfg(target_os = "windows")]
    let host_abi = "win64";
    #[cfg(not(target_os = "windows"))]
    let host_abi = "sysv";
    strip_cfg_for(
        program,
        std::env::consts::OS,
        std::env::consts::ARCH,
        host_abi,
    )
}

/// Strip @cfg-disabled syntax for an explicit target before semantic analysis.
/// `@bound(param, Trait)` attributes written by the parser for `[T: Trait]`.
pub(super) fn bound_attributes(attributes: &[crate::parser::ast::Attribute]) -> Vec<(String, String)> {
    use crate::parser::ast::{AttrArg, AttrVal};
    attributes
        .iter()
        .filter(|attribute| attribute.name == "bound")
        .filter_map(|attribute| match attribute.args.as_slice() {
            [
                AttrArg::Positional(AttrVal::Str(param)),
                AttrArg::Positional(AttrVal::Str(bound)),
            ] => Some((param.clone(), bound.clone())),
            _ => None,
        })
        .collect()
}

pub fn strip_cfg_for(
    program: &Program,
    target_os: &str,
    target_arch: &str,
    target_abi: &str,
) -> Program {
    strip_cfg_matching(program, &mut |_, attributes| {
        item_should_include_for(attributes, target_os, target_arch, target_abi)
    })
}

fn strip_cfg_matching(
    program: &Program,
    enabled: &mut impl FnMut(Span, &[Attribute]) -> bool,
) -> Program {
    fn strip_block(block: &Block, enabled: &mut impl FnMut(Span, &[Attribute]) -> bool) -> Block {
        let mut stmts = Vec::new();
        for stmt in &block.stmts {
            match &stmt.node {
                StmtKind::CfgBlock { condition, body } => {
                    if enabled(stmt.span, std::slice::from_ref(condition)) {
                        stmts.extend(strip_block(body, enabled).stmts);
                    }
                }
                StmtKind::If {
                    condition,
                    then_block,
                    else_if,
                    else_block,
                } => {
                    stmts.push(Spanned::new(
                        StmtKind::If {
                            condition: condition.clone(),
                            then_block: strip_block(then_block, enabled),
                            else_if: else_if
                                .iter()
                                .map(|(c, b)| (c.clone(), strip_block(b, enabled)))
                                .collect(),
                            else_block: else_block
                                .as_ref()
                                .map(|block| strip_block(block, enabled)),
                        },
                        stmt.span,
                    ));
                }
                StmtKind::For { kind, body } => {
                    stmts.push(Spanned::new(
                        StmtKind::For {
                            kind: kind.clone(),
                            body: strip_block(body, enabled),
                        },
                        stmt.span,
                    ));
                }
                StmtKind::UnsafeBlock { body } => {
                    stmts.push(Spanned::new(
                        StmtKind::UnsafeBlock {
                            body: strip_block(body, enabled),
                        },
                        stmt.span,
                    ));
                }
                _ => stmts.push(stmt.clone()),
            }
        }
        Block {
            stmts,
            span: block.span,
        }
    }

    fn strip_fn(node: &ItemKind, enabled: &mut impl FnMut(Span, &[Attribute]) -> bool) -> ItemKind {
        match node {
            ItemKind::Fn {
                name,
                name_span,
                return_ty,
                params,
                body,
                attributes,
                pub_fn,
                unsafe_fn,
                generic_params,
                c_variadic,
            } => ItemKind::Fn {
                name: name.clone(),
                name_span: *name_span,
                return_ty: return_ty.clone(),
                params: params.clone(),
                body: body.as_ref().map(|block| strip_block(block, enabled)),
                attributes: {
                    let mut kept: Vec<Attribute> = attributes
                        .iter()
                        .filter(|attribute| attribute.name != "cfg")
                        .cloned()
                        .collect();
                    // The selected body may differ between targets: compile-time
                    // evaluation must not bake it into a constant (D-032), or
                    // one function would compile differently in a universal
                    // QZI and a native build.
                    let selected = attributes.iter().any(|attribute| attribute.name == "cfg")
                        || body.as_ref().is_some_and(block_has_cfg);
                    if selected {
                        kept.push(Attribute {
                            name: CFG_SELECTED_ATTRIBUTE.to_string(),
                            args: Vec::new(),
                            span: attributes.first().map_or(Span::new(0, 0, 0, 0), |attribute| attribute.span),
                        });
                    }
                    kept
                },
                pub_fn: *pub_fn,
                unsafe_fn: *unsafe_fn,
                generic_params: generic_params.clone(),
                c_variadic: *c_variadic,
            },
            other => other.clone(),
        }
    }

    fn remove_cfg_attributes(node: &mut ItemKind) {
        let attributes = match node {
            ItemKind::Fn { attributes, .. }
            | ItemKind::Struct { attributes, .. }
            | ItemKind::Trait { attributes, .. }
            | ItemKind::Enum { attributes, .. }
            | ItemKind::TypeAlias { attributes, .. }
            | ItemKind::ForeignGlobal { attributes, .. } => Some(attributes),
            ItemKind::Import(import_path) => Some(&mut import_path.attributes),
            _ => None,
        };
        if let Some(attributes) = attributes {
            attributes.retain(|attribute| attribute.name != "cfg");
        }
    }

    let mut items = Vec::new();
    for item in &program.items {
        let attrs: Option<&[Attribute]> = match &item.node {
            ItemKind::Fn { attributes, .. }
            | ItemKind::Struct { attributes, .. }
            | ItemKind::Trait { attributes, .. }
            | ItemKind::Enum { attributes, .. }
            | ItemKind::TypeAlias { attributes, .. }
            | ItemKind::ForeignGlobal { attributes, .. } => Some(attributes),
            ItemKind::Import(import_path) => Some(&import_path.attributes),
            _ => None,
        };
        if attrs.is_some_and(|attributes| !enabled(item.span, attributes)) {
            continue;
        }
        let mut node = match &item.node {
            ItemKind::Impl {
                trait_ty,
                for_ty,
                methods,
            } => {
                let mut active_methods = Vec::new();
                for method in methods {
                    if let ItemKind::Fn { attributes, .. } = &method.node
                        && !enabled(method.span, attributes)
                    {
                        continue;
                    }
                    active_methods.push(Spanned::new(strip_fn(&method.node, enabled), method.span));
                }
                ItemKind::Impl {
                    trait_ty: trait_ty.clone(),
                    for_ty: for_ty.clone(),
                    methods: active_methods,
                }
            }
            ItemKind::Fn { .. } => strip_fn(&item.node, enabled),
            other => other.clone(),
        };
        remove_cfg_attributes(&mut node);
        items.push(Spanned::new(node, item.span));
    }
    let stripped = Program {
        items,
        span: program.span,
    };
    expand_serialize_derives(&stripped)
}

/// Build compiler-owned implementations for the first `Serialize` derive
/// matrix. The parsed program stays immutable: this returns a distinct AST
/// which is then analyzed and compiled through the ordinary impl-method path.
///
/// Generated spans live outside source ranges so they cannot collide with user
/// annotations or source diagnostics. The public source still owns the derive
/// declaration and its field metadata; this lowered AST is deliberately not a
/// user-visible metaprogramming facility.
/// D-026: `@serde("json", ...)` on a struct requests the listed formats'
/// codecs; `@serde` keys on a field rename it (see [`serde_key`]). JSON lowers
/// to the `@derive(Serialize, Deserialize)` and `@json(name=...)` metadata
/// that the codec generator already consumes, so field keys apply equally to
/// a struct that derives the JSON traits directly.
fn desugar_serde_attributes(program: &Program) -> Program {
    let mut items = Vec::with_capacity(program.items.len());
    for item in &program.items {
        let mut item = item.clone();
        if let ItemKind::Struct {
            attributes, fields, ..
        } = &mut item.node
        {
            let serde = attributes
                .iter()
                .find(|attribute| attribute.name == "serde")
                .cloned();
            let json_format = serde.as_ref().is_some_and(|serde| {
                serde.args.iter().any(|argument| {
                    matches!(argument, AttrArg::Positional(AttrVal::Str(format)) if format == "json")
                })
            });
            let derives_json = attributes.iter().any(|attribute| {
                attribute.name == "derive"
                    && attribute.args.iter().any(|argument| {
                        matches!(argument, AttrArg::Positional(AttrVal::Ident(name))
                            if name == "Serialize" || name == "Deserialize")
                    })
            });
            if json_format && !derives_json {
                attributes.push(Attribute {
                    name: "derive".to_string(),
                    args: vec![
                        AttrArg::Positional(AttrVal::Ident("Serialize".to_string())),
                        AttrArg::Positional(AttrVal::Ident("Deserialize".to_string())),
                    ],
                    span: serde.as_ref().map_or(item.span, |serde| serde.span),
                });
            }
            if json_format || derives_json {
                for field in fields.iter_mut() {
                    if field
                        .attributes
                        .iter()
                        .any(|attribute| attribute.name == "json")
                    {
                        continue;
                    }
                    let Some(span) = field
                        .attributes
                        .iter()
                        .find(|attribute| attribute.name == "serde")
                        .map(|attribute| attribute.span)
                    else {
                        continue;
                    };
                    let key = serde_key(&field.attributes, "json", &field.name);
                    if key != field.name {
                        field.attributes.push(Attribute {
                            name: "json".to_string(),
                            args: vec![AttrArg::KeyValue("name".to_string(), AttrVal::Str(key))],
                            span,
                        });
                    }
                }
            }
        }
        items.push(item);
    }
    Program {
        items,
        span: program.span,
    }
}

/// D-026: the key of a field or enum variant in `format`.
/// `@serde("format:key")` wins over `@serde("*:key")`, which the bare
/// `@serde("key")` abbreviates; without either, `declared` is the key.
/// Format names other than the built-in ones are accepted so formats built on
/// top of serialization can read their own keys.
pub(crate) fn serde_key(attributes: &[Attribute], format: &str, declared: &str) -> String {
    let mut every_format = None;
    let arguments = attributes
        .iter()
        .filter(|attribute| attribute.name == "serde")
        .flat_map(|attribute| attribute.args.iter());
    for argument in arguments {
        let AttrArg::Positional(AttrVal::Str(value)) = argument else {
            continue;
        };
        match value.split_once(':') {
            Some((selector, key)) if selector == format => return key.to_string(),
            Some(("*", key)) => {
                every_format.get_or_insert(key);
            }
            None => {
                every_format.get_or_insert(value.as_str());
            }
            Some(_) => {}
        }
    }
    every_format.unwrap_or(declared).to_string()
}

fn enum_json_tag(variant: &EnumVariant) -> String {
    serde_key(&variant.attributes, "json", &variant.name)
}

pub(crate) fn expand_serialize_derives(program: &Program) -> Program {
    let mut desugared = desugar_serde_attributes(program);
    expand_impl_target_aliases(&mut desugared);
    let program = &desugared;
    struct Builder {
        next: usize,
        /// The generic struct being derived and its parameters: its own
        /// name is spelled with them (`Pair[T]`) in generated types.
        generic_self: Option<(String, Vec<String>)>,
    }

    impl Builder {
        fn span(&mut self) -> Span {
            let start = self.next;
            self.next = self.next.saturating_add(1);
            Span::new(0, 0, start, self.next)
        }

        fn expr(&mut self, node: ExprKind) -> Expr {
            let span = self.span();
            Spanned::new(node, span)
        }

        fn ty(&mut self, node: TypeKind) -> Type {
            let span = self.span();
            Spanned::new(node, span)
        }

        fn named_ty(&mut self, name: &str) -> Type {
            let params = match &self.generic_self {
                Some((own, params)) if own == name => params.clone(),
                _ => Vec::new(),
            };
            let type_args = params
                .iter()
                .map(|param| {
                    self.ty(TypeKind::Named {
                        name: param.clone(),
                        type_args: Vec::new(),
                    })
                })
                .collect();
            self.ty(TypeKind::Named {
                name: name.to_string(),
                type_args,
            })
        }

        fn array_ty(&mut self, element: TypeKind) -> Type {
            let element = self.ty(element);
            self.ty(TypeKind::Named {
                name: "Array".to_string(),
                type_args: vec![element],
            })
        }

        fn ident(&mut self, name: &str) -> Expr {
            self.expr(ExprKind::Ident(name.to_string()))
        }

        fn field(&mut self, object: Expr, name: &str) -> Expr {
            self.expr(ExprKind::Field {
                object: Box::new(object),
                name: name.to_string(),
            })
        }

        fn method_call(&mut self, object: Expr, method: &str, args: Vec<Expr>) -> Expr {
            self.expr(ExprKind::MethodCall {
                object: Box::new(object),
                method: method.to_string(),
                type_args: Vec::new(),
                args,
                named_args: Vec::new(),
            })
        }

        fn stmt(&mut self, node: StmtKind) -> Stmt {
            let span = self.span();
            Spanned::new(node, span)
        }

        fn string_literal(&mut self, value: String) -> Expr {
            self.expr(ExprKind::Literal(Literal::String(value)))
        }

        fn try_expr(&mut self, value: Expr) -> Expr {
            self.expr(ExprKind::Try {
                expr: Box::new(value),
            })
        }

        fn reference(&mut self, value: Expr) -> Expr {
            self.expr(ExprKind::Unary {
                op: UnaryOpKind::Ref,
                expr: Box::new(value),
            })
        }

        fn call(&mut self, callee: &str, args: Vec<Expr>) -> Expr {
            let callee = self.ident(callee);
            self.expr(ExprKind::Call {
                callee: Box::new(callee),
                type_args: Vec::new(),
                args,
                named_args: Vec::new(),
            })
        }

        /// `codec.<function>(args)`.
        fn codec_call(&mut self, function: &str, args: Vec<Expr>) -> Expr {
            let codec = self.ident("codec");
            self.method_call(codec, function, args)
        }

        /// A (possibly module-qualified) type name as an expression.
        fn type_path(&mut self, name: &str) -> Expr {
            let mut segments = name.split('.');
            let first = segments.next().unwrap_or(name);
            let mut path = self.ident(first);
            for segment in segments {
                path = self.field(path, segment);
            }
            path
        }

        fn local(&mut self, name: &str, ty: Option<TypeKind>, value: Expr, mutable: bool) -> Stmt {
            let ty = ty.map(|ty| self.ty(ty));
            self.local_with_type(name, ty, value, mutable)
        }

        fn local_with_type(&mut self, name: &str, ty: Option<Type>, value: Expr, mutable: bool) -> Stmt {
            let node = if mutable {
                StmtKind::Var {
                    name: name.to_string(),
                    ty,
                    value: Some(value),
                    attributes: Vec::new(),
                }
            } else {
                StmtKind::Const {
                    name: name.to_string(),
                    ty,
                    value,
                    attributes: Vec::new(),
                }
            };
            self.stmt(node)
        }

        fn block(&mut self, stmts: Vec<Stmt>) -> Block {
            let span = self.span();
            Block { stmts, span }
        }

        /// `<decoder>(text)?` for one JSON value of the codec element type.
        fn decode_value(&mut self, value: &CodecValue, text: Expr) -> Expr {
            self.decode_value_at(value, text, None)
        }

        fn decode_value_at(&mut self, value: &CodecValue, text: Expr, origin: Option<Span>) -> Expr {
            let decoded = match value {
                CodecValue::Scalar(scalar) => self.codec_call(&format!("decode_{scalar}"), vec![text]),
                CodecValue::Text => self.codec_call("decode_string", vec![text]),
                CodecValue::Struct(name) => {
                    let mut ty = self.type_path(name);
                    if let Some(span) = origin {
                        ty.span = span;
                    }
                    self.method_call(ty, "from_json", vec![text])
                }
            };
            self.try_expr(decoded)
        }
    }

    fn derive_span(attributes: &[Attribute], trait_name: &str) -> Option<Span> {
        attributes.iter().find_map(|attribute| {
            (attribute.name == "derive"
                && attribute.args.iter().any(|argument| {
                    matches!(argument, AttrArg::Positional(AttrVal::Ident(name)) if name == trait_name)
                }))
            .then_some(attribute.span)
        })
    }

    fn serialize_derive_span(attributes: &[Attribute]) -> Option<Span> {
        derive_span(attributes, "Serialize")
    }

    fn json_field_name(field: &AggregateField) -> String {
        field
            .attributes
            .iter()
            .find(|attribute| attribute.name == "json")
            .and_then(|attribute| match attribute.args.as_slice() {
                [AttrArg::KeyValue(key, AttrVal::Str(value))] if key == "name" => {
                    Some(value.clone())
                }
                _ => None,
            })
            .unwrap_or_else(|| field.name.clone())
    }

    /// The formats listed by a struct's `@serde(...)` attribute.
    fn serde_formats(attributes: &[Attribute]) -> Vec<String> {
        attributes
            .iter()
            .filter(|attribute| attribute.name == "serde")
            .flat_map(|attribute| attribute.args.iter())
            .filter_map(|argument| match argument {
                AttrArg::Positional(AttrVal::Str(value)) => Some(value.clone()),
                _ => None,
            })
            .collect()
    }

    /// A field's key in `format` (see [`serde_key`]).
    fn serde_field_key(field: &AggregateField, format: &str) -> String {
        serde_key(&field.attributes, format, &field.name)
    }

    /// `@serde("ini")`: `impl IniSerialize` (`to_ini_writer`) and
    /// `impl IniDeserialize` (`from_ini_section`). Scalar and `String` fields
    /// are `key = value` lines, `Option` fields may be absent, and struct
    /// fields are `[key]` sections.
    fn ini_impls(builder: &mut Builder, name: &str, fields: &[AggregateField], span: Span) -> Vec<Item> {
        let module_call = |builder: &mut Builder, function: &str, type_args: Vec<Type>, args: Vec<Expr>| {
            let module = builder.ident("ini");
            builder.expr(ExprKind::MethodCall {
                object: Box::new(module),
                method: function.to_string(),
                type_args,
                args,
                named_args: Vec::new(),
            })
        };
        // to_ini_writer
        let mut statements = Vec::new();
        let writer_type = builder.ident("IniWriter");
        let writer_value = builder.method_call(writer_type, "new", Vec::new());
        statements.push(builder.local("__quazi_ini", None, writer_value, true));
        let mut values = Vec::new();
        for field in fields {
            let Some(shape) = codec_field(&field.ty.node) else {
                continue;
            };
            let key = serde_field_key(field, "ini");
            let receiver = builder.ident("self");
            let value = builder.field(receiver, &field.name);
            let key_literal = builder.string_literal(key.clone());
            let writer = builder.ident("__quazi_ini");
            let method = match &shape {
                CodecField::Required(CodecValue::Struct(_)) => "section",
                CodecField::Required(_) => "entry",
                CodecField::Optional(_) => "optional",
                CodecField::Array(_) => continue,
            };
            let call = builder.method_call(writer, method, vec![key_literal, value]);
            statements.push(builder.stmt(StmtKind::ExprStmt(call)));
            // from_ini_section value for this field.
            let document = builder.ident("document");
            let key_literal = builder.string_literal(key);
            let decoded = match &shape {
                CodecField::Required(CodecValue::Struct(nested)) => {
                    let owner = builder.type_path(nested);
                    builder.method_call(owner, "from_ini_section", vec![document, key_literal])
                }
                CodecField::Required(_) | CodecField::Optional(_) => {
                    let section = builder.ident("section");
                    let element = match &shape {
                        CodecField::Optional(_) => match &field.ty.node {
                            TypeKind::Named { type_args, .. } => type_args[0].clone(),
                            _ => continue,
                        },
                        _ => field.ty.clone(),
                    };
                    let function = if matches!(shape, CodecField::Optional(_)) { "read_optional" } else { "read" };
                    module_call(builder, function, vec![element], vec![document, section, key_literal])
                }
                CodecField::Array(_) => continue,
            };
            let decoded = builder.try_expr(decoded);
            values.push((field.name.clone(), decoded));
        }
        let writer = builder.ident("__quazi_ini");
        statements.push(builder.stmt(StmtKind::Return(Some(writer))));
        let body = builder.block(statements);
        let self_type = builder.named_ty(name);
        let writer_result = builder.named_ty("IniWriter");
        let self_span = builder.span();
        let to_ini = Spanned::new(
            ItemKind::Fn {
                name: "to_ini_writer".to_string(),
                name_span: None,
                generic_params: Vec::new(),
                params: vec![Param {
                    name: "self".to_string(),
                    name_span: self_span,
                    ty: self_type,
                    variadic: false,
                    attributes: Vec::new(),
                }],
                return_ty: writer_result,
                body: Some(body),
                attributes: vec![Attribute { name: "ignore".to_string(), args: Vec::new(), span }],
                unsafe_fn: false,
                pub_fn: true,
                c_variadic: false,
            },
            span,
        );
        let value = builder.expr(ExprKind::StructInit {
            name: name.to_string(),
            fields: values,
        });
        let result = builder.call("Ok", vec![value]);
        let return_statement = builder.stmt(StmtKind::Return(Some(result)));
        let body = builder.block(vec![return_statement]);
        let document_inner = builder.named_ty("IniDocument");
        let document_type = builder.ty(TypeKind::Ref { inner: Box::new(document_inner) });
        let section_type = builder.ty(TypeKind::Str);
        let value_type = builder.named_ty(name);
        let error_type = builder.named_ty("IniDecodeError");
        let result_type = builder.ty(TypeKind::Named {
            name: "Result".to_string(),
            type_args: vec![value_type, error_type],
        });
        let document_span = builder.span();
        let section_span = builder.span();
        // Only scalar fields read their own section.
        let reads_section = fields.iter().any(|field| {
            matches!(codec_field(&field.ty.node), Some(CodecField::Optional(_)) | Some(CodecField::Required(CodecValue::Scalar(_) | CodecValue::Text)))
        });
        let section_name = if reads_section { "section" } else { "_section" };
        let from_ini = Spanned::new(
            ItemKind::Fn {
                name: "from_ini_section".to_string(),
                name_span: None,
                generic_params: Vec::new(),
                params: vec![
                    Param { name: "document".to_string(), name_span: document_span, ty: document_type, variadic: false, attributes: Vec::new() },
                    Param { name: section_name.to_string(), name_span: section_span, ty: section_type, variadic: false, attributes: vec![Attribute { name: "ignore".to_string(), args: Vec::new(), span }] },
                ],
                return_ty: result_type,
                body: Some(body),
                attributes: vec![Attribute { name: "ignore".to_string(), args: Vec::new(), span }],
                unsafe_fn: false,
                pub_fn: true,
                c_variadic: false,
            },
            span,
        );
        let serialize_trait = builder.named_ty("IniSerialize");
        let deserialize_trait = builder.named_ty("IniDeserialize");
        let for_serialize = builder.named_ty(name);
        let for_deserialize = builder.named_ty(name);
        vec![
            Spanned::new(ItemKind::Impl { trait_ty: Some(serialize_trait), for_ty: for_serialize, methods: vec![to_ini] }, span),
            Spanned::new(ItemKind::Impl { trait_ty: Some(deserialize_trait), for_ty: for_deserialize, methods: vec![from_ini] }, span),
        ]
    }

    /// `impl Type { pub fn from_json(source: str) Result[Type, DecodeError] }`:
    /// one pass over the object finds every expected key (unknown and
    /// repeated keys are errors, maintainer answer В19В), then each field is
    /// decoded by its type; an `Option` field is `None` when missing or null.
    fn deserialize_impl(
        builder: &mut Builder,
        name: &str,
        fields: &[AggregateField],
        derive_span: Span,
    ) -> Vec<Item> {
        let mut statements = Vec::new();
        let array_type = builder.ident("Array");
        let keys_value = builder.method_call(array_type, "new", Vec::new());
        let keys_type = builder.array_ty(TypeKind::Str);
        statements.push(builder.stmt(StmtKind::Var {
            name: "__quazi_json_keys".to_string(),
            ty: Some(keys_type),
            value: Some(keys_value),
            attributes: Vec::new(),
        }));
        for field in fields {
            let key = builder.string_literal(json_field_name(field));
            let keys = builder.ident("__quazi_json_keys");
            let call = builder.method_call(keys, "push", vec![key]);
            statements.push(builder.stmt(StmtKind::ExprStmt(call)));
        }
        let codec = builder.ident("codec");
        let source = builder.ident("source");
        let keys = builder.ident("__quazi_json_keys");
        let keys_ref = builder.expr(ExprKind::Unary {
            op: UnaryOpKind::Ref,
            expr: Box::new(keys),
        });
        let spans = builder.method_call(codec, "object_fields", vec![source, keys_ref]);
        let spans = builder.expr(ExprKind::Try {
            expr: Box::new(spans),
        });
        statements.push(builder.stmt(StmtKind::Var {
            name: "__quazi_json_spans".to_string(),
            ty: None,
            value: Some(spans),
            attributes: Vec::new(),
        }));
        // Each field decodes in its own generated method, which keeps every
        // function small however many fields the struct has.
        let mut values = Vec::new();
        let mut helpers = Vec::new();
        for (index, field) in fields.iter().enumerate() {
            let Some(shape) = codec_field(&field.ty.node) else {
                // Rejected by `validate_derived_codec_fields`.
                continue;
            };
            let value_name = format!("__quazi_json_value_{index}");
            let raw_name = format!("__quazi_json_raw_{index}");
            let mut field_statements = Vec::new();
            let raw_function = match shape {
                CodecField::Optional(_) => "optional_raw",
                _ => "field_raw",
            };
            let source = builder.ident("source");
            let spans = builder.ident("__quazi_json_spans");
            let position = builder.expr(ExprKind::Literal(Literal::Int(index as u64)));
            let raw = builder.codec_call(raw_function, vec![source, spans, position]);
            let raw = builder.try_expr(raw);
            field_statements.push(builder.local(&raw_name, None, raw, false));
            match &shape {
                CodecField::Required(value) => {
                    let raw = builder.ident(&raw_name);
                    let text = builder.method_call(raw, "as_str", Vec::new());
                    let decoded = builder.decode_value(value, text);
                    field_statements.push(builder.local(
                        &value_name,
                        Some(field.ty.node.clone()),
                        decoded,
                        false,
                    ));
                }
                CodecField::Optional(value) => {
                    // var value: Option[T] = None;
                    // if (raw.is_some()) { const text = raw.unwrap(); value = Some(decode(text)?); }
                    let none = builder.ident("None");
                    field_statements.push(builder.local(
                        &value_name,
                        Some(field.ty.node.clone()),
                        none,
                        true,
                    ));
                    let raw = builder.ident(&raw_name);
                    let present = builder.method_call(raw, "is_some", Vec::new());
                    let text_name = format!("__quazi_json_text_{index}");
                    let raw = builder.ident(&raw_name);
                    let text = builder.method_call(raw, "unwrap", Vec::new());
                    let text_ty = TypeKind::Named {
                        name: "String".to_string(),
                        type_args: Vec::new(),
                    };
                    let text_statement = builder.local(&text_name, Some(text_ty), text, false);
                    let text = builder.ident(&text_name);
                    let text = builder.method_call(text, "as_str", Vec::new());
                    let decoded = builder.decode_value(value, text);
                    let some = builder.call("Some", vec![decoded]);
                    let target = builder.ident(&value_name);
                    let assign = builder.expr(ExprKind::Assign {
                        target: Box::new(target),
                        value: Box::new(some),
                    });
                    let assign = builder.stmt(StmtKind::ExprStmt(assign));
                    let then_block = builder.block(vec![text_statement, assign]);
                    field_statements.push(builder.stmt(StmtKind::If {
                        condition: present,
                        then_block,
                        else_if: Vec::new(),
                        else_block: None,
                    }));
                }
                CodecField::Array(value) => {
                    // const items = codec.array_items(raw.as_str())?;
                    // var value: Array[T] = Array.new();
                    // for item : items { value.push(decode(item.as_str())?); }
                    let items_name = format!("__quazi_json_items_{index}");
                    let raw = builder.ident(&raw_name);
                    let text = builder.method_call(raw, "as_str", Vec::new());
                    let items = builder.codec_call("array_items", vec![text]);
                    let items = builder.try_expr(items);
                    field_statements.push(builder.local(&items_name, None, items, false));
                    let array = builder.ident("Array");
                    let empty = builder.method_call(array, "new", Vec::new());
                    field_statements.push(builder.local(
                        &value_name,
                        Some(field.ty.node.clone()),
                        empty,
                        true,
                    ));
                    let item_name = format!("__quazi_json_item_{index}");
                    let item = builder.ident(&item_name);
                    let text = builder.method_call(item, "as_str", Vec::new());
                    let decoded = builder.decode_value(value, text);
                    let target = builder.ident(&value_name);
                    let push = builder.method_call(target, "push", vec![decoded]);
                    let push = builder.stmt(StmtKind::ExprStmt(push));
                    let body = builder.block(vec![push]);
                    let items = builder.ident(&items_name);
                    let var_span = builder.span();
                    field_statements.push(builder.stmt(StmtKind::For {
                        kind: ForLoop::Each {
                            vars: vec![item_name],
                            var_spans: vec![var_span],
                            iter: ForIter::Iter(Box::new(items)),
                        },
                        body,
                    }));
                }
            }
            let value = builder.ident(&value_name);
            let result = builder.call("Ok", vec![value]);
            field_statements.push(builder.stmt(StmtKind::Return(Some(result))));
            let helper_name = format!("__quazi_json_field_{index}");
            let source_type = builder.ty(TypeKind::Str);
            let spans_element = builder.ty(TypeKind::Usize);
            let spans_array = builder.ty(TypeKind::Named {
                name: "Array".to_string(),
                type_args: vec![spans_element],
            });
            let spans_type = builder.ty(TypeKind::Ref {
                inner: Box::new(spans_array),
            });
            let value_type = builder.ty(field.ty.node.clone());
            let error_type = builder.named_ty("DecodeError");
            let result_type = builder.ty(TypeKind::Named {
                name: "Result".to_string(),
                type_args: vec![value_type, error_type],
            });
            let body = builder.block(field_statements);
            let source_span = builder.span();
            let spans_span = builder.span();
            helpers.push(Spanned::new(
                ItemKind::Fn {
                    name: helper_name.clone(),
                    name_span: None,
                    generic_params: Vec::new(),
                    params: vec![
                        Param {
                            name: "source".to_string(),
                            name_span: source_span,
                            ty: source_type,
                            variadic: false,
                            attributes: Vec::new(),
                        },
                        Param {
                            name: "__quazi_json_spans".to_string(),
                            name_span: spans_span,
                            ty: spans_type,
                            variadic: false,
                            attributes: Vec::new(),
                        },
                    ],
                    return_ty: result_type,
                    body: Some(body),
                    attributes: Vec::new(),
                    unsafe_fn: false,
                    pub_fn: false,
                    c_variadic: false,
                },
                derive_span,
            ));
            let owner = builder.type_path(name);
            let source = builder.ident("source");
            let spans = builder.ident("__quazi_json_spans");
            let spans = builder.reference(spans);
            let decoded = builder.method_call(owner, &helper_name, vec![source, spans]);
            let decoded = builder.try_expr(decoded);
            values.push((field.name.clone(), decoded));
        }
        let value = builder.expr(ExprKind::StructInit {
            name: name.to_string(),
            fields: values,
        });
        let ok = builder.ident("Ok");
        let result = builder.expr(ExprKind::Call {
            callee: Box::new(ok),
            type_args: Vec::new(),
            args: vec![value],
            named_args: Vec::new(),
        });
        statements.push(builder.stmt(StmtKind::Return(Some(result))));
        let body_span = builder.span();
        let source_type = builder.ty(TypeKind::Str);
        let value_type = builder.named_ty(name);
        let error_type = builder.named_ty("DecodeError");
        let result_type = builder.ty(TypeKind::Named {
            name: "Result".to_string(),
            type_args: vec![value_type, error_type],
        });
        let for_type = builder.named_ty(name);
        let method = Spanned::new(
            ItemKind::Fn {
                name: "from_json".to_string(),
                name_span: None,
                generic_params: Vec::new(),
                params: vec![Param {
                    name: "source".to_string(),
                    name_span: builder.span(),
                    ty: source_type,
                    variadic: false,
                    attributes: Vec::new(),
                }],
                return_ty: result_type,
                body: Some(Block {
                    stmts: statements,
                    span: body_span,
                }),
                attributes: Vec::new(),
                unsafe_fn: false,
                pub_fn: true,
                c_variadic: false,
            },
            derive_span,
        );
        // `from_json` implements `codec.Deserialize`; the per-field helpers
        // stay inherent in their own impl.
        let deserialize_trait = builder.named_ty("Deserialize");
        let helper_type = builder.named_ty(name);
        vec![
            Spanned::new(
                ItemKind::Impl {
                    trait_ty: Some(deserialize_trait),
                    for_ty: for_type,
                    methods: vec![method],
                },
                derive_span,
            ),
            Spanned::new(
                ItemKind::Impl {
                    trait_ty: None,
                    for_ty: helper_type,
                    methods: helpers,
                },
                derive_span,
            ),
        ]
    }

    fn enum_codec_method(
        builder: &mut Builder,
        name: &str,
        parameter: &str,
        parameter_type: Type,
        result: Type,
        error: &str,
        statements: Vec<Stmt>,
        public: bool,
        span: Span,
    ) -> Item {
        let error = builder.named_ty(error);
        let result = builder.ty(TypeKind::Named {
            name: "Result".into(),
            type_args: vec![result, error],
        });
        Spanned::new(
            ItemKind::Fn {
                name: name.into(),
                name_span: None,
                generic_params: Vec::new(),
                params: vec![Param {
                    name: parameter.into(),
                    name_span: builder.span(),
                    ty: parameter_type,
                    variadic: false,
                    attributes: Vec::new(),
                }],
                return_ty: result,
                body: Some(builder.block(statements)),
                attributes: Vec::new(),
                unsafe_fn: false,
                pub_fn: public,
                c_variadic: false,
            },
            span,
        )
    }

    fn enum_invalid_value(builder: &mut Builder) -> Expr {
        let error = builder.ident("DecodeError");
        let value = builder.field(error, "InvalidValue");
        builder.call("Err", vec![value])
    }

    fn enum_tag_literal(builder: &mut Builder, variant: &EnumVariant) -> Expr {
        let tag = enum_json_tag(variant).replace('{', "{{").replace('}', "}}");
        builder.string_literal(tag)
    }

    fn enum_serialize(
        builder: &mut Builder,
        name: &str,
        variants: &[EnumVariant],
        shapes: &[Vec<CodecField>],
        span: Span,
    ) -> Item {
        let mut arms = Vec::new();
        for (variant, shapes) in variants.iter().zip(shapes) {
            let mut sub_patterns = Vec::new();
            let mut encoded = Vec::new();
            let tag = enum_tag_literal(builder, variant);
            for (slot, shape) in shapes.iter().enumerate() {
                let binding = format!("__quazi_json_payload_{slot}");
                sub_patterns.push(Spanned::new(PatternKind::Bind(binding.clone()), builder.span()));
                let value = builder.ident(&binding);
                let encoded_value = match shape {
                    CodecField::Required(_) => builder.method_call(value, "to_json", Vec::new()),
                    CodecField::Optional(_) => builder.codec_call("optional_json", vec![value]),
                    CodecField::Array(_) => builder.codec_call("array_json", vec![value]),
                };
                encoded.push(builder.try_expr(encoded_value));
            }
            let value = if encoded.is_empty() {
                builder.method_call(tag, "to_json", Vec::new())
            } else {
                let payload = if encoded.len() == 1 {
                    encoded.pop().unwrap()
                } else {
                    let array = builder.ident("Array");
                    let values = builder.method_call(array, "from", encoded);
                    let encoded = builder.codec_call("tuple_json", vec![values]);
                    builder.try_expr(encoded)
                };
                builder.codec_call("tagged_json", vec![tag, payload])
            };
            let pattern = Spanned::new(
                PatternKind::Variant {
                    enum_name: Some(name.into()),
                    variant: variant.name.clone(),
                    sub_patterns,
                },
                builder.span(),
            );
            arms.push(MatchArm { pattern, guard: None, expr: value, span: builder.span() });
        }
        let receiver = builder.ident("self");
        let value = builder.expr(ExprKind::Match { scrutinee: Box::new(receiver), arms });
        let statement = builder.stmt(StmtKind::Return(Some(value)));
        let owner = builder.named_ty(name);
        let result = builder.named_ty("String");
        let method = enum_codec_method(builder, "to_json", "self", owner, result, "EncodeError",
            vec![statement], true, span);
        Spanned::new(
            ItemKind::Impl {
                trait_ty: Some(builder.named_ty("Serialize")),
                for_ty: builder.named_ty(name),
                methods: vec![method],
            },
            span,
        )
    }

    fn decode_enum_payload(
        builder: &mut Builder,
        shape: &CodecField,
        ty: &Type,
        raw: &str,
        output: &str,
        statements: &mut Vec<Stmt>,
    ) {
        let raw = builder.ident(raw);
        match shape {
            CodecField::Required(codec) => {
                let decoded = builder.decode_value_at(codec, raw, Some(ty.span));
                statements.push(builder.local_with_type(output, Some(ty.clone()), decoded, false));
            }
            CodecField::Optional(codec) => {
                let none = builder.ident("None");
                statements.push(builder.local_with_type(output, Some(ty.clone()), none, true));
                let null = builder.string_literal("null".into());
                let is_some = builder.expr(ExprKind::Binary {
                    left: Box::new(raw.clone()),
                    op: BinOpKind::NotEq,
                    right: Box::new(null),
                });
                let decoded = builder.decode_value_at(codec, raw, Some(ty.span));
                let some = builder.call("Some", vec![decoded]);
                let target = builder.ident(output);
                let assign = builder.expr(ExprKind::Assign {
                    target: Box::new(target),
                    value: Box::new(some),
                });
                let assign = builder.stmt(StmtKind::ExprStmt(assign));
                let then_block = builder.block(vec![assign]);
                statements.push(builder.stmt(StmtKind::If {
                    condition: is_some,
                    then_block,
                    else_if: Vec::new(),
                    else_block: None,
                }));
            }
            CodecField::Array(codec) => {
                let items = builder.codec_call("array_items", vec![raw]);
                let items = builder.try_expr(items);
                let array = builder.ident("Array");
                let values = builder.method_call(array, "new", Vec::new());
                statements.push(builder.local_with_type(output, Some(ty.clone()), values, true));
                let item_name = format!("{output}_item");
                let item = builder.ident(&item_name);
                let text = builder.method_call(item, "as_str", Vec::new());
                let decoded = builder.decode_value_at(codec, text, Some(ty.span));
                let target = builder.ident(output);
                let push = builder.method_call(target, "push", vec![decoded]);
                let push = builder.stmt(StmtKind::ExprStmt(push));
                let body = builder.block(vec![push]);
                let span = builder.span();
                statements.push(builder.stmt(StmtKind::For {
                    kind: ForLoop::Each {
                        vars: vec![item_name],
                        var_spans: vec![span],
                        iter: ForIter::Iter(Box::new(items)),
                    },
                    body,
                }));
            }
        }
    }

    fn enum_deserialize_case(
        builder: &mut Builder,
        name: &str,
        variant: &EnumVariant,
        shapes: &[CodecField],
        helper: &str,
        span: Span,
    ) -> Item {
        let mut statements = Vec::new();
        if shapes.len() > 1 {
            let payload = builder.ident("__quazi_json_payload");
            let text = builder.method_call(payload, "as_str", Vec::new());
            let parts = builder.codec_call("array_items", vec![text]);
            let parts = builder.try_expr(parts);
            statements.push(builder.local("__quazi_json_parts", None, parts, false));
            let parts = builder.ident("__quazi_json_parts");
            let len = builder.method_call(parts, "len", Vec::new());
            let count = builder.expr(ExprKind::Literal(Literal::Int(shapes.len() as u64)));
            let mismatch = builder.expr(ExprKind::Binary {
                left: Box::new(len),
                op: BinOpKind::NotEq,
                right: Box::new(count),
            });
            let invalid = enum_invalid_value(builder);
            let invalid = builder.stmt(StmtKind::Return(Some(invalid)));
            let then_block = builder.block(vec![invalid]);
            statements.push(builder.stmt(StmtKind::If {
                condition: mismatch,
                then_block,
                else_if: Vec::new(),
                else_block: None,
            }));
        }
        let mut args = Vec::new();
        for (index, (shape, ty)) in shapes.iter().zip(&variant.payload_types).enumerate() {
            let source = if shapes.len() > 1 {
                let parts = builder.ident("__quazi_json_parts");
                let position = builder.expr(ExprKind::Literal(Literal::Int(index as u64)));
                builder.method_call(parts, "get_ref", vec![position])
            } else {
                builder.ident("__quazi_json_payload")
            };
            let text = builder.method_call(source, "as_str", Vec::new());
            let raw = format!("__quazi_json_raw_{index}");
            statements.push(builder.local(&raw, None, text, false));
            let value = format!("__quazi_json_value_{index}");
            decode_enum_payload(builder, shape, ty, &raw, &value, &mut statements);
            args.push(builder.ident(&value));
        }
        let owner = builder.ident(name);
        let value = if args.is_empty() {
            builder.field(owner, &variant.name)
        } else {
            builder.method_call(owner, &variant.name, args)
        };
        let ty = TypeKind::Named { name: name.into(), type_args: Vec::new() };
        statements.push(builder.local("__quazi_json_case", Some(ty), value, false));
        let value = builder.ident("__quazi_json_case");
        let ok = builder.call("Ok", vec![value]);
        statements.push(builder.stmt(StmtKind::Return(Some(ok))));
        let input = builder.named_ty("String");
        let output = builder.named_ty(name);
        enum_codec_method(builder, helper, "__quazi_json_payload", input, output, "DecodeError",
            statements, false, span)
    }

    fn enum_deserialize(
        builder: &mut Builder,
        name: &str,
        variants: &[EnumVariant],
        shapes: &[Vec<CodecField>],
        span: Span,
    ) -> [Item; 2] {
        let mut statements = Vec::new();
        for (binding, element) in [
            ("__quazi_json_tags", TypeKind::Str),
            ("__quazi_json_payloads", TypeKind::Bool),
        ] {
            let array = builder.ident("Array");
            let new = builder.method_call(array, "new", Vec::new());
            let ty = builder.array_ty(element).node;
            statements.push(builder.local(binding, Some(ty), new, true));
        }
        let mut helpers = Vec::new();
        let mut dispatch = Vec::new();
        for (index, (variant, shapes)) in variants.iter().zip(shapes).enumerate() {
            let tags = builder.ident("__quazi_json_tags");
            let tag = enum_tag_literal(builder, variant);
            let push = builder.method_call(tags, "push", vec![tag]);
            statements.push(builder.stmt(StmtKind::ExprStmt(push)));
            let payloads = builder.ident("__quazi_json_payloads");
            let value = builder.expr(ExprKind::Literal(Literal::Bool(!shapes.is_empty())));
            let push = builder.method_call(payloads, "push", vec![value]);
            statements.push(builder.stmt(StmtKind::ExprStmt(push)));
            let helper = format!("__quazi_json_case_{index}");
            helpers.push(enum_deserialize_case(builder, name, variant, shapes, &helper, span));
            let owner = builder.ident(name);
            let payload = builder.ident("__quazi_json_payload");
            let call = builder.method_call(owner, &helper, vec![payload]);
            let ret = builder.stmt(StmtKind::Return(Some(call)));
            let then_block = builder.block(vec![ret]);
            let selected = builder.ident("__quazi_json_index");
            let discriminant = builder.expr(ExprKind::Literal(Literal::Int(index as u64)));
            let condition = builder.expr(ExprKind::Binary {
                left: Box::new(selected),
                op: BinOpKind::EqEq,
                right: Box::new(discriminant),
            });
            dispatch.push(builder.stmt(StmtKind::If {
                condition, then_block, else_if: Vec::new(), else_block: None,
            }));
        }
        let source = builder.ident("source");
        let tags = builder.ident("__quazi_json_tags");
        let tags = builder.reference(tags);
        let payloads = builder.ident("__quazi_json_payloads");
        let payloads = builder.reference(payloads);
        let parsed = builder.codec_call("enum_input", vec![source, tags, payloads]);
        let parsed = builder.try_expr(parsed);
        statements.push(builder.local("__quazi_json_input", None, parsed, false));
        let input = builder.ident("__quazi_json_input");
        let index = builder.field(input, "index");
        statements.push(builder.local("__quazi_json_index", Some(TypeKind::Usize), index, false));
        let input = builder.ident("__quazi_json_input");
        let payload = builder.field(input, "payload");
        statements.push(builder.local("__quazi_json_payload", None, payload, false));
        statements.extend(dispatch);
        let fallback = enum_invalid_value(builder);
        statements.push(builder.stmt(StmtKind::Return(Some(fallback))));
        let input = builder.ty(TypeKind::Str);
        let output = builder.named_ty(name);
        let method = enum_codec_method(builder, "from_json", "source", input, output, "DecodeError",
            statements, true, span);
        [
            Spanned::new(ItemKind::Impl {
                trait_ty: Some(builder.named_ty("Deserialize")), for_ty: builder.named_ty(name),
                methods: vec![method],
            }, span),
            Spanned::new(ItemKind::Impl {
                trait_ty: None, for_ty: builder.named_ty(name), methods: helpers,
            }, span),
        ]
    }

    let aliases = derive_alias_map(program);
    let mut builder = Builder {
        next: 1_000_000_000,
        generic_self: None,
    };
    let mut items = program.items.clone();
    for item in &program.items {
        if let ItemKind::Enum { name, generic_params, variants, attributes, .. } = &item.node {
            // `@derive(Copy)`: an empty `impl Copy` (payloads are checked in
            // `validate_copy_impls`).
            if let Some(copy_span) = derive_span(attributes, "Copy") {
                let type_args = generic_params.iter().map(|param| builder.named_ty(param)).collect();
                let for_ty = builder.ty(TypeKind::Named { name: name.clone(), type_args });
                let copy_trait = builder.named_ty("Copy");
                items.push(Spanned::new(
                    ItemKind::Impl { trait_ty: Some(copy_trait), for_ty, methods: Vec::new() },
                    copy_span,
                ));
            }
            let serialize = derive_span(attributes, "Serialize");
            let deserialize = derive_span(attributes, "Deserialize");
            if (serialize.is_none() && deserialize.is_none())
                || !generic_params.is_empty()
                || variants.is_empty()
            {
                continue;
            }
            let Some(shapes) = variants.iter().map(|variant| {
                variant.payload_types.iter().map(|ty| {
                    codec_field(&derive_field_type(&ty.node, &aliases, 0))
                }).collect::<Option<Vec<_>>>()
            }).collect::<Option<Vec<_>>>() else {
                continue;
            };
            if let Some(span) = serialize {
                items.push(enum_serialize(&mut builder, name, variants, &shapes, span));
            }
            if let Some(span) = deserialize {
                items.extend(enum_deserialize(&mut builder, name, variants, &shapes, span));
            }
            continue;
        }
        let ItemKind::Struct {
            name,
            generic_params,
            fields,
            is_union,
            attributes,
            ..
        } = &item.node
        else {
            continue;
        };
        // `@derive(Copy)`: an empty `impl Copy` (fields are checked in
        // `validate_copy_impls`).
        if let Some(copy_span) = derive_span(attributes, "Copy") {
            let type_args = generic_params.iter().map(|param| builder.named_ty(param)).collect();
            let for_ty = builder.ty(TypeKind::Named { name: name.clone(), type_args });
            let copy_trait = builder.named_ty("Copy");
            items.push(Spanned::new(
                ItemKind::Impl { trait_ty: Some(copy_trait), for_ty, methods: Vec::new() },
                copy_span,
            ));
        }
        // C11 stage 1: a generic struct derives only `Serialize` (its
        // `Deserialize` is rejected in declaration); generated types spell
        // the struct with its parameters.
        if *is_union {
            continue;
        }
        builder.generic_self = (!generic_params.is_empty()).then(|| (name.clone(), generic_params.clone()));
        let fields: Vec<AggregateField> = fields
            .iter()
            .map(|field| {
                let mut field = field.clone();
                field.ty.node = derive_field_type(&field.ty.node, &aliases, 0);
                field
            })
            .collect();
        let fields = fields.as_slice();
        if builder.generic_self.is_none() && serde_formats(attributes).iter().any(|format| format == "ini") {
            let span = attributes
                .iter()
                .find(|attribute| attribute.name == "serde")
                .map_or(item.span, |attribute| attribute.span);
            items.extend(ini_impls(&mut builder, name, fields, span));
        }
        if builder.generic_self.is_none() && let Some(derive_span) = derive_span(attributes, "Deserialize") {
            items.extend(deserialize_impl(&mut builder, name, fields, derive_span));
        }
        let Some(derive_span) = serialize_derive_span(attributes) else {
            continue;
        };
        // A field of an unbounded type parameter is reported by
        // `validate_derived_codec_fields`; generating its `to_json` call
        // would only add a second error inside generated code.
        if !generic_params.is_empty() {
            let bounds = bound_attributes(attributes);
            let unbounded = fields.iter().any(|field| {
                let value = match codec_field(&field.ty.node) {
                    Some(CodecField::Required(value) | CodecField::Optional(value) | CodecField::Array(value)) => value,
                    None => return false,
                };
                matches!(&value, CodecValue::Struct(param) if generic_params.contains(param)
                    && !bounds.iter().any(|(bounded, bound)| bounded == param && bound == "Serialize"))
            });
            if unbounded {
                continue;
            }
        }

        let mut statements = Vec::new();
        let array_type = builder.ident("Array");
        let keys_value = builder.method_call(array_type, "new", Vec::new());
        let keys_type = builder.array_ty(TypeKind::Str);
        let keys_statement = builder.stmt(StmtKind::Var {
            name: "__quazi_json_keys".to_string(),
            ty: Some(keys_type),
            value: Some(keys_value),
            attributes: Vec::new(),
        });
        statements.push(keys_statement);
        for field in fields {
            let key = builder.string_literal(json_field_name(field));
            let keys = builder.ident("__quazi_json_keys");
            let call = builder.method_call(keys, "push", vec![key]);
            statements.push(builder.stmt(StmtKind::ExprStmt(call)));
        }

        let array_type = builder.ident("Array");
        let values_value = builder.method_call(array_type, "new", Vec::new());
        let values_type = builder.array_ty(TypeKind::Named {
            name: "String".to_string(),
            type_args: Vec::new(),
        });
        let values_statement = builder.stmt(StmtKind::Var {
            name: "__quazi_json_values".to_string(),
            ty: Some(values_type),
            value: Some(values_value),
            attributes: Vec::new(),
        });
        statements.push(values_statement);
        for field in fields {
            let Some(shape) = codec_field(&field.ty.node) else {
                // Rejected by `validate_derived_codec_fields`.
                continue;
            };
            let receiver = builder.ident("self");
            let field_value = builder.field(receiver, &field.name);
            // A String field is encoded through its borrowed view; every other
            // field moves out of the consumed receiver into its encoder.
            let encoded = match shape {
                CodecField::Required(CodecValue::Text) => {
                    let view = builder.method_call(field_value, "as_str", Vec::new());
                    builder.method_call(view, "to_json", Vec::new())
                }
                CodecField::Required(_) => builder.method_call(field_value, "to_json", Vec::new()),
                CodecField::Optional(_) => builder.codec_call("optional_json", vec![field_value]),
                CodecField::Array(_) => builder.codec_call("array_json", vec![field_value]),
            };
            let value = builder.expr(ExprKind::Try {
                expr: Box::new(encoded),
            });
            let values = builder.ident("__quazi_json_values");
            let call = builder.method_call(values, "push", vec![value]);
            statements.push(builder.stmt(StmtKind::ExprStmt(call)));
        }

        let codec = builder.ident("codec");
        let keys = builder.ident("__quazi_json_keys");
        let values = builder.ident("__quazi_json_values");
        let result = builder.method_call(codec, "object", vec![keys, values]);
        statements.push(builder.stmt(StmtKind::Return(Some(result))));
        let body_span = builder.span();
        // A generated impl is not present in the parsed source. Give it the
        // derive attribute's span so any semantic conflict (for example, an
        // explicit Serialize impl) points at actionable user source instead
        // of a synthetic 0:0 location.
        let method_span = derive_span;
        let receiver_type = builder.named_ty(name);
        let string_type = builder.named_ty("String");
        let error_type = builder.named_ty("EncodeError");
        let result_type = builder.ty(TypeKind::Named {
            name: "Result".to_string(),
            type_args: vec![string_type, error_type],
        });
        let serialize_trait = builder.named_ty("Serialize");
        let for_type = builder.named_ty(name);
        let method = Spanned::new(
            ItemKind::Fn {
                name: "to_json".to_string(),
                name_span: None,
                generic_params: Vec::new(),
                params: vec![Param {
                    name: "self".to_string(),
                    name_span: builder.span(),
                    ty: receiver_type,
                    variadic: false,
                    attributes: Vec::new(),
                }],
                return_ty: result_type,
                body: Some(Block {
                    stmts: statements,
                    span: body_span,
                }),
                attributes: Vec::new(),
                unsafe_fn: false,
                pub_fn: true,
                c_variadic: false,
            },
            method_span,
        );
        let impl_span = derive_span;
        items.push(Spanned::new(
            ItemKind::Impl {
                trait_ty: Some(serialize_trait),
                for_ty: for_type,
                methods: vec![method],
            },
            impl_span,
        ));
    }
    Program {
        items,
        span: program.span,
    }
}

/// Type aliases declared in the program being expanded: name → (parameters,
/// aliased type). Derived codecs choose a field's shape before semantic
/// analysis, so they expand these aliases syntactically.
type DeriveAliases<'a> = HashMap<&'a str, (&'a [String], &'a TypeKind)>;

fn derive_alias_map(program: &Program) -> DeriveAliases<'_> {
    program
        .items
        .iter()
        .filter_map(|item| match &item.node {
            ItemKind::TypeAlias {
                name,
                generic_params,
                aliased_type,
                ..
            } => Some((name.as_str(), (generic_params.as_slice(), &aliased_type.node))),
            _ => None,
        })
        .collect()
}

/// Methods are registered under the name of their type, so `impl Sh for QI`
/// with `type QI = Q[String]` is an impl for `Q[String]` (plan C20ie: the
/// methods were found for no type).
fn expand_impl_target_aliases(program: &mut Program) {
    let mut targets = Vec::new();
    {
        let aliases = derive_alias_map(program);
        if aliases.is_empty() {
            return;
        }
        for (index, item) in program.items.iter().enumerate() {
            if let ItemKind::Impl { for_ty, .. } = &item.node
                && let Some(target) = aliased_impl_target(&for_ty.node, &aliases)
            {
                targets.push((index, target));
            }
        }
    }
    for (index, target) in targets {
        if let ItemKind::Impl { for_ty, .. } = &mut program.items[index].node {
            for_ty.node = target;
        }
    }
}

/// The type an alias `ty` names, itself no alias. The arguments stay as
/// written: a bare one may be a binder of the impl.
fn aliased_impl_target(ty: &TypeKind, aliases: &DeriveAliases<'_>) -> Option<TypeKind> {
    let mut target = None;
    for _ in 0..16 {
        let TypeKind::Named { name, type_args } = target.as_ref().unwrap_or(ty) else {
            break;
        };
        let Some((params, aliased)) = aliases
            .get(name.as_str())
            .or_else(|| name.rsplit_once('.').and_then(|(_, leaf)| aliases.get(leaf)))
        else {
            break;
        };
        if params.len() != type_args.len() {
            break;
        }
        let substitution: HashMap<String, TypeKind> = params
            .iter()
            .cloned()
            .zip(type_args.iter().map(|argument| argument.node.clone()))
            .collect();
        target = Some(substitute_type_kind(aliased, &substitution));
    }
    target
}

/// `ty` with the program's aliases expanded, as derived codecs see it.
fn derive_field_type(ty: &TypeKind, aliases: &DeriveAliases<'_>, depth: usize) -> TypeKind {
    let TypeKind::Named { name, type_args } = ty else {
        return ty.clone();
    };
    let arguments: Vec<Type> = type_args
        .iter()
        .map(|argument| Spanned::new(derive_field_type(&argument.node, aliases, depth + 1), argument.span))
        .collect();
    if depth < 16
        && let Some((params, aliased)) = aliases.get(name.as_str()).or_else(|| {
            // The current nominal namespace has one declaration per leaf,
            // including aliases. Semantic validation still checks the path.
            name.rsplit_once('.').and_then(|(_, leaf)| aliases.get(leaf))
        })
        && params.len() == arguments.len()
    {
        let substitution: HashMap<String, TypeKind> = params
            .iter()
            .cloned()
            .zip(arguments.iter().map(|argument| argument.node.clone()))
            .collect();
        return derive_field_type(&substitute_type_kind(aliased, &substitution), aliases, depth + 1);
    }
    TypeKind::Named {
        name: name.clone(),
        type_args: arguments,
    }
}

/// One JSON value of a derived codec field: a primitive number or `bool`
/// (named by its `std.codec` decoder suffix), a `String`, or a struct with its
/// own Serialize impl or `from_json`.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum CodecValue {
    Scalar(&'static str),
    Text,
    Struct(String),
}

/// How a derived codec encodes a field: one value, an `Option` that is `null`
/// or missing for `None`, or an `Array` of values.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum CodecField {
    Required(CodecValue),
    Optional(CodecValue),
    Array(CodecValue),
}

fn codec_value(ty: &TypeKind) -> Option<CodecValue> {
    let scalar = match ty {
        TypeKind::Bool => "bool",
        TypeKind::Int8 => "i8",
        TypeKind::Int16 => "i16",
        TypeKind::Int32 => "i32",
        TypeKind::Int64 => "i64",
        TypeKind::Uint8 => "u8",
        TypeKind::Uint16 => "u16",
        TypeKind::Uint32 => "u32",
        TypeKind::Uint64 => "u64",
        TypeKind::Isize => "isize",
        TypeKind::Usize => "usize",
        TypeKind::Float32 => "f32",
        TypeKind::Float64 => "f64",
        TypeKind::Named { name, type_args } if type_args.is_empty() => {
            return Some(if name == "String" {
                CodecValue::Text
            } else {
                CodecValue::Struct(name.clone())
            });
        }
        _ => return None,
    };
    Some(CodecValue::Scalar(scalar))
}

/// The derived codec shape of a field type, or `None` when unsupported.
pub(super) fn codec_field(ty: &TypeKind) -> Option<CodecField> {
    match ty {
        TypeKind::Named { name, type_args } if type_args.len() == 1 && name == "Option" => {
            codec_value(&type_args[0].node).map(CodecField::Optional)
        }
        TypeKind::Named { name, type_args } if type_args.len() == 1 && name == "Array" => {
            codec_value(&type_args[0].node).map(CodecField::Array)
        }
        other => codec_value(other).map(CodecField::Required),
    }
}

/// Whether two field shapes generate the same code: the same container and
/// the same element kind (structs compare equal whatever their spelling).
fn same_codec_shape(left: Option<&CodecField>, right: Option<&CodecField>) -> bool {
    let kind = |value: &CodecValue| match value {
        CodecValue::Struct(_) => None,
        other => Some(other.clone()),
    };
    match (left, right) {
        (Some(CodecField::Required(a)), Some(CodecField::Required(b)))
        | (Some(CodecField::Optional(a)), Some(CodecField::Optional(b)))
        | (Some(CodecField::Array(a)), Some(CodecField::Array(b))) => kind(a) == kind(b),
        _ => false,
    }
}

impl Analyzer {
    fn validate_enum_codec_tags(&mut self, program: &Program, aliases: &DeriveAliases<'_>) {
        for item in &program.items {
            let ItemKind::Enum { name, generic_params, variants, attributes, .. } = &item.node else {
                continue;
            };
            let derive = attributes.iter().find(|attribute| {
                attribute.name == "derive" && attribute.args.iter().any(|arg| {
                    matches!(arg, AttrArg::Positional(AttrVal::Ident(name))
                        if name == "Serialize" || name == "Deserialize")
                })
            });
            if let Some(derive) = derive
                && (!generic_params.is_empty() || variants.is_empty())
            {
                self.push_error(derive.span, "S14",
                    format!("JSON derivation requires a nonempty, nongeneric enum, got `{name}`"));
            }
            let mut tags = HashMap::new();
            for variant in variants {
                for tag in variant
                    .attributes
                    .iter()
                    .filter(|attribute| attribute.name == "tag")
                {
                    self.push_error(
                        tag.span,
                        "S06",
                        "@tag was replaced by @serde: write @serde(\"name\") or @serde(\"json:name\")"
                            .into(),
                    );
                }
                self.validate_serde_keys(&variant.attributes, derive.is_some(), "enum");
                if derive.is_some() {
                    let name = enum_json_tag(variant);
                    let key_span = variant
                        .attributes
                        .iter()
                        .find(|attribute| attribute.name == "serde")
                        .map_or(variant.span, |attribute| attribute.span);
                    if let Some(previous) = tags.insert(name.clone(), &variant.name) {
                        self.push_error(
                            key_span,
                            "S06",
                            format!(
                                "JSON tag `{name}` is used by `{previous}` and `{}`",
                                variant.name
                            ),
                        );
                    }
                    for payload in &variant.payload_types {
                        if codec_field(&derive_field_type(&payload.node, aliases, 0)).is_none() {
                            self.push_error(payload.span, "S14",
                                format!("unsupported JSON payload type `{}` for enum variant `{}`",
                                    payload.node, variant.name));
                        }
                    }
                }
            }
        }
    }

    /// A derived codec field must have a supported shape; a nested struct
    /// must implement `Serialize` (or define `from_json` for Deserialize).
    /// D-026 `@serde` arguments: struct formats and field keys.
    fn validate_serde_attributes(&mut self, program: &Program) {
        const IMPLEMENTED: [&str; 2] = ["json", "ini"];
        for item in &program.items {
            let ItemKind::Struct { attributes, fields, .. } = &item.node else {
                continue;
            };
            let serde = attributes.iter().find(|attribute| attribute.name == "serde");
            if let Some(serde) = serde {
                if serde.args.is_empty() {
                    self.push_error(serde.span, "S06", "@serde on a struct lists its formats, e.g. @serde(\"json\")".to_string());
                }
                for argument in &serde.args {
                    match argument {
                        AttrArg::Positional(AttrVal::Str(format)) if IMPLEMENTED.contains(&format.as_str()) => {}
                        AttrArg::Positional(AttrVal::Str(format)) if format.contains([':', '*']) => {
                            self.push_error(serde.span, "S06", format!("@serde on a struct lists formats; put the key \"{format}\" on a field"));
                        }
                        AttrArg::Positional(AttrVal::Str(format)) => {
                            self.push_error(serde.span, "S14", format!("@serde format \"{format}\" has no built-in codec yet; supported: json, ini"));
                        }
                        _ => self.push_error(serde.span, "S06", "@serde formats are strings such as \"json\"".to_string()),
                    }
                }
            }
            let ini = serde.is_some_and(|serde| {
                serde.args.iter().any(|argument| matches!(argument, AttrArg::Positional(AttrVal::Str(format)) if format == "ini"))
            });
            if ini {
                for field in fields {
                    let resolved = self.resolve_type_aliases(&field.ty.node);
                    let message = match codec_field(&resolved) {
                        Some(CodecField::Array(_)) => Some("INI has no arrays".to_string()),
                        Some(CodecField::Optional(CodecValue::Struct(_))) => Some("an INI section cannot be optional".to_string()),
                        Some(CodecField::Required(CodecValue::Struct(nested))) => {
                            let nested_has_section = self.struct_defs.get(&nested).is_some_and(|nested_fields| {
                                nested_fields.iter().any(|(_, ty)| {
                                    matches!(codec_field(&self.resolve_type_aliases(ty)), Some(CodecField::Required(CodecValue::Struct(_))) | Some(CodecField::Optional(CodecValue::Struct(_))))
                                })
                            });
                            nested_has_section.then(|| format!("`{nested}` is an INI section, so it cannot contain struct fields (sections do not nest)"))
                        }
                        None => Some("unsupported field type".to_string()),
                        _ => None,
                    };
                    if let Some(message) = message {
                        self.push_error(field.ty.span, "S14", format!("@serde(\"ini\") field '{}': {message}", field.name));
                    }
                }
            }
            let derives_json = attributes.iter().any(|attribute| {
                attribute.name == "derive"
                    && attribute.args.iter().any(|argument| {
                        matches!(argument, AttrArg::Positional(AttrVal::Ident(name))
                            if name == "Serialize" || name == "Deserialize")
                    })
            });
            for field in fields {
                self.validate_serde_keys(
                    &field.attributes,
                    serde.is_some() || derives_json,
                    "struct",
                );
            }
            let json = derives_json
                || serde.is_some_and(|serde| {
                    serde.args.iter().any(|argument| {
                        matches!(argument, AttrArg::Positional(AttrVal::Str(format)) if format == "json")
                    })
                });
            for (format, label) in [("json", "JSON"), ("ini", "INI")] {
                if (format == "json" && !json) || (format == "ini" && !ini) {
                    continue;
                }
                let mut keys: HashMap<String, &str> = HashMap::new();
                for field in fields {
                    let explicit_json = (format == "json")
                        .then(|| {
                            field.attributes.iter().find_map(|attribute| {
                                match attribute.args.as_slice() {
                                    [AttrArg::KeyValue(key, AttrVal::Str(value))]
                                        if attribute.name == "json" && key == "name" =>
                                    {
                                        Some(value.clone())
                                    }
                                    _ => None,
                                }
                            })
                        })
                        .flatten();
                    let key = explicit_json
                        .unwrap_or_else(|| serde_key(&field.attributes, format, &field.name));
                    // An INI key cannot contain its own syntax.
                    if format == "ini"
                        && (key.contains(['=', '[', ']', ';', '#', '\n', '\r'])
                            || key.trim() != key)
                    {
                        let span = field
                            .attributes
                            .iter()
                            .find(|attribute| attribute.name == "serde")
                            .map_or(field.ty.span, |attribute| attribute.span);
                        self.push_error(
                            span,
                            "S06",
                            format!(
                                "INI key '{key}' of field '{}' cannot contain `=`, `[`, `]`, `;`, `#`, line breaks or surrounding spaces",
                                field.name
                            ),
                        );
                    }
                    if let Some(previous) = keys.insert(key.clone(), &field.name) {
                        let span = field
                            .attributes
                            .iter()
                            .find(|attribute| attribute.name == "json" || attribute.name == "serde")
                            .map_or(field.ty.span, |attribute| attribute.span);
                        self.push_error(
                            span,
                            "S06",
                            format!(
                                "{label} key '{key}' is used by both '{previous}' and '{}'",
                                field.name
                            ),
                        );
                    }
                }
            }
        }
    }

    /// D-026 keys on one field or enum variant: strings `"key"`, `"*:key"` or
    /// `"format:key"`, at most one key per format selector. `requested` is
    /// whether the owning declaration asks for serialization.
    fn validate_serde_keys(&mut self, attributes: &[Attribute], requested: bool, owner: &str) {
        const KEY_FORMS: &str = "@serde(\"key\"), @serde(\"*:key\") or @serde(\"json:key\")";
        let mut selectors = HashSet::new();
        for attribute in attributes
            .iter()
            .filter(|attribute| attribute.name == "serde")
        {
            if !requested {
                let formats = if owner == "struct" {
                    " or @serde(\"json\")"
                } else {
                    ""
                };
                self.push_error(
                    attribute.span,
                    "S06",
                    format!(
                        "@serde keys need a serialized {owner}: add @derive(Serialize, Deserialize){formats}"
                    ),
                );
            }
            if attribute.args.is_empty() {
                self.push_error(
                    attribute.span,
                    "S06",
                    format!("@serde here names a key: {KEY_FORMS}"),
                );
            }
            for argument in &attribute.args {
                let AttrArg::Positional(AttrVal::Str(value)) = argument else {
                    self.push_error(
                        attribute.span,
                        "S06",
                        format!("@serde keys are strings: {KEY_FORMS}"),
                    );
                    continue;
                };
                let (selector, key) = value.split_once(':').unwrap_or(("*", value.as_str()));
                let identifier = selector
                    .chars()
                    .next()
                    .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
                    && selector
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_');
                // Built-in format names are lowercase; `JSON:key` would
                // otherwise be accepted as an unknown format and ignored.
                let miscased = ["json", "ini"]
                    .into_iter()
                    .find(|format| selector != *format && selector.eq_ignore_ascii_case(format));
                if let Some(format) = miscased {
                    self.push_error(
                        attribute.span,
                        "S06",
                        format!("@serde format `{selector}` is spelled `{format}`"),
                    );
                }
                if selector != "*" && !identifier {
                    self.push_error(
                        attribute.span,
                        "S06",
                        format!(
                            "@serde format `{selector}` must be `*` or a format name such as `json`"
                        ),
                    );
                }
                if key.is_empty() || key.contains('\0') {
                    self.push_error(
                        attribute.span,
                        "S06",
                        "@serde key must be nonempty and contain no NUL".into(),
                    );
                }
                if !selectors.insert(selector.to_string()) {
                    let target = if selector == "*" {
                        "every format".to_string()
                    } else {
                        format!("`{selector}`")
                    };
                    self.push_error(
                        attribute.span,
                        "S06",
                        format!("@serde gives {target} more than one key"),
                    );
                }
            }
        }
    }

    /// `impl Copy for S` (derived or written) needs every field of a struct,
    /// or every payload of an enum, to be `Copy` (its own type parameters
    /// count as Copy: `P[T]` is Copy exactly when `T` is) and no consuming
    /// `free` hook.
    fn validate_copy_impls(&mut self, program: &Program) {
        let enum_params: HashMap<String, Vec<String>> = program
            .items
            .iter()
            .filter_map(|item| match &item.node {
                ItemKind::Enum { name, generic_params, .. } => Some((name.clone(), generic_params.clone())),
                _ => None,
            })
            .collect();
        for item in &program.items {
            let ItemKind::Impl { trait_ty: Some(trait_ty), for_ty, .. } = &item.node else {
                continue;
            };
            if semantic_trait_short_name(&trait_ty.node) != Some("Copy") {
                continue;
            }
            let name = declare::type_kind_base_name(&for_ty.node);
            let enum_fields = self.enums.get(&name).map(|info| {
                info.order
                    .iter()
                    .flat_map(|variant| {
                        info.variant_fields
                            .get(variant)
                            .cloned()
                            .unwrap_or_default()
                            .into_iter()
                            .enumerate()
                            .map(move |(index, ty)| (format!("{variant}.{index}"), ty))
                    })
                    .collect::<Vec<_>>()
            });
            let (fields, params) = match (self.struct_defs.get(&name).cloned(), enum_fields) {
                (Some(fields), _) => (fields, self.struct_generic_params.get(&name).cloned().unwrap_or_default()),
                (None, Some(payloads)) => (payloads, enum_params.get(&name).cloned().unwrap_or_default()),
                (None, None) => {
                    self.push_error(item.span, "S14", format!("`Copy` can only be implemented for structs and enums, not `{name}`"));
                    continue;
                }
            };
            if self.consuming_receiver_methods.contains(&format!("{name}.free")) {
                self.push_error(item.span, "S14", format!("`{name}` has a `free` hook, so it cannot be `Copy`"));
            }
            for (field, ty) in fields {
                let resolved = self.resolve_type_aliases(&ty);
                let own_param = matches!(&resolved, TypeKind::Named { name, type_args }
                    if type_args.is_empty() && params.contains(name));
                if !own_param && !self.is_copy_type(&resolved) {
                    let what = if self.enums.contains_key(&name) { "payload" } else { "field" };
                    self.push_error(item.span, "S14", format!("`{name}` cannot be `Copy`: {what} `{field}` has type `{resolved}`, which is not `Copy`"));
                }
            }
        }
    }

    fn validate_derived_codec_fields(&mut self, program: &Program) {
        self.validate_copy_impls(program);
        self.validate_serde_attributes(program);
        let aliases = derive_alias_map(program);
        self.validate_enum_codec_tags(program, &aliases);
        // The shape each field is generated with, from its source spelling.
        let generated: HashMap<(&str, &str), Option<CodecField>> = program
            .items
            .iter()
            .filter_map(|item| match &item.node {
                ItemKind::Struct { name, fields, .. } => Some((name, fields)),
                _ => None,
            })
            .flat_map(|(name, fields)| {
                let aliases = &aliases;
                fields.iter().map(move |field| {
                    (
                        (name.as_str(), field.name.as_str()),
                        codec_field(&derive_field_type(&field.ty.node, aliases, 0)),
                    )
                })
            })
            .collect();
        let derives: Vec<_> = self.serialization_derives.values().cloned().collect();
        for derive in derives {
            for trait_name in ["Serialize", "Deserialize"] {
                if !derive.requested_traits.iter().any(|name| name == trait_name) {
                    continue;
                }
                // `Deserialize` of a generic struct is rejected once, in
                // declaration (C11 stage 1).
                if trait_name == "Deserialize" && !derive.generic_params.is_empty() {
                    continue;
                }
                for field in &derive.fields {
                    let resolved = self.resolve_type_aliases(&field.ty);
                    let shape = codec_field(&resolved);
                    // A struct this program does not spell was expanded elsewhere.
                    let source_shape = generated
                        .get(&(derive.type_name.as_str(), field.name.as_str()))
                        .cloned()
                        .unwrap_or_else(|| shape.clone());
                    if shape.is_some() && !same_codec_shape(shape.as_ref(), source_shape.as_ref()) {
                        self.push_error(
                            field.span,
                            "S14",
                            format!(
                                "{trait_name} cannot see through the alias used by field '{}'; write its type {resolved} directly or through an alias declared in the same file",
                                field.name
                            ),
                        );
                        continue;
                    }
                    let value = match shape {
                        Some(
                            CodecField::Required(value)
                            | CodecField::Optional(value)
                            | CodecField::Array(value),
                        ) => value,
                        None => {
                            self.push_error(
                                field.span,
                                "S14",
                                format!(
                                    "{trait_name} does not support field '{}' of type {resolved}; supported fields are bool, integers, f32, f64, String, structs implementing it, and Option or Array of those",
                                    field.name
                                ),
                            );
                            continue;
                        }
                    };
                    let CodecValue::Struct(name) = value else {
                        continue;
                    };
                    if derive.generic_params.contains(&name) {
                        let bounded = self.generic_bounds.get(&derive.type_name).is_some_and(|bounds| {
                            bounds.iter().any(|(param, bound)| *param == name && bound == trait_name)
                        });
                        if !bounded {
                            self.push_error(
                                field.span,
                                "S14",
                                format!(
                                    "{trait_name} field '{}' has the type parameter {name}; bound it: `{}[{name}: {trait_name}]`",
                                    field.name, derive.type_name
                                ),
                            );
                        }
                        continue;
                    }
                    let implemented = if trait_name == "Serialize" {
                        self.trait_impls
                            .get(&name)
                            .is_some_and(|traits| traits.contains("Serialize"))
                    } else {
                        self.resolve_symbol(&format!("{name}.from_json")).is_some()
                    };
                    if !implemented {
                        let requirement = if trait_name == "Serialize" {
                            "implement Serialize"
                        } else {
                            "define `from_json` (for example with @derive(Deserialize))"
                        };
                        self.push_error(
                            field.span,
                            "S14",
                            format!(
                                "{trait_name} field '{}' has type {name}, which does not {requirement}",
                                field.name
                            ),
                        );
                    }
                }
            }
        }
    }
}

impl Analyzer {
    pub fn new() -> Self {
        Self {
            scopes: vec![HashMap::new()],
            finished_scopes: Vec::new(),
            errors: Vec::new(),
            bc_loop_exits: Vec::new(),
            bc_release_points: Vec::new(),
            bc_lent_places: HashSet::new(),
            bc_stmt_liveness: Vec::new(),
            bc_stored_loans: BTreeSet::new(),
            alias_resolution_errors: std::cell::RefCell::new(std::collections::BTreeMap::new()),
            symbolic_specialization_names: HashSet::new(),
            concrete_specialization_ids: BTreeSet::new(),
            warnings: Vec::new(),
            suggestions: Vec::new(),
            used_import_paths: BTreeSet::new(),
            pub_import_spans: Vec::new(),
            unused_import_paths: BTreeSet::new(),
            annotated_exprs: Vec::new(),
            binding_declarations: Vec::new(),
            binding_imports: Vec::new(),
            constant_evaluations: Vec::new(),
            wide_constants: Vec::new(),
            untyped_shifts: HashSet::new(),
            deferred_module_constants: Vec::new(),
            compile_time_functions: BTreeSet::new(),
            inline_candidates: Vec::new(),
            enums: HashMap::new(),
            match_candidates: Vec::new(),
            non_exhaustive_matches: Vec::new(),
            exhaustiveness_checks: 0,
            dependency_edges: BTreeSet::new(),
            call_dependencies: HashMap::new(),
            result_retention: std::collections::BTreeMap::new(),
            specialized_result_retention: std::collections::BTreeMap::new(),
            fresh_result_intrinsics: HashSet::new(),
            retention_intrinsics: HashMap::new(),
            pure_value_intrinsics: HashSet::new(),
            retention_annotation_index: HashMap::new(),
            source_call_effects: HashMap::new(),
            indirect_call_types: Vec::new(),
            dynamic_call_sites: Vec::new(),
            method_call_effects: Vec::new(),
            inert_method_calls: HashMap::new(),
            format_method_calls: HashMap::new(),
            typed_inert_candidates: Vec::new(),
            typed_inert_calls: HashSet::new(),
            ownership_call_sites: HashMap::new(),
            ownership_target_places: HashMap::new(),
            ownership_read_places: HashMap::new(),
            ownership_return_places: HashMap::new(),
            ownership_capture_places: HashMap::new(),
            ownership_returned_calls: HashMap::new(),
            called_functions: BTreeSet::new(),
            call_counts: HashMap::new(),
            current_function: Vec::new(),
            current_return_type: None,
            current_generic_params: Vec::new(),
            math_optimizations: Vec::new(),
            lazy_import_accesses: HashMap::new(),
            lazy_import_hints: Vec::new(),
            unreachable_functions: BTreeSet::new(),
            unsafe_depth: 0,
            unsafe_bodies: HashSet::new(),
            text_made_from: HashSet::new(),
            loop_depth: 0,
            initialization_loops: Vec::new(),
            initialization_condition: None,
            initialization_reachable: true,
            terminal_statements: BTreeSet::new(),
            match_pattern_tags: HashMap::new(),
            format_template_literals: std::collections::HashSet::new(),
            trait_depth: 0,
            main_takes_args: false,
            test_functions: Vec::new(),
            const_patterns: Vec::new(),
            variant_bindings: Vec::new(),
            operator_calls: Vec::new(),
            referent_places: Vec::new(),
            identity_casts: Vec::new(),
            scrutinee_origins: Default::default(),
            unbounded_specializations: false,
            accessed_referents: HashSet::new(),
            format_placeholder_depth: 0,
            untyped_exprs: Vec::new(),
            library_char_ranges: Vec::new(),
            source_files: Vec::new(),
            warning_ignore_regions: Vec::new(),
            checked_string_abi: None,
            runtime_panic_span: None,
            runtime_panic_name: None,
            type_name_bindings: HashMap::new(),
            source_type_contexts: type_context::SourceTypeContexts::default(),
            pending_type_imports: Vec::new(),
            display_requirements: Vec::new(),
            display_requirement_bytes: 0,
            namespaced_paths: std::collections::HashSet::new(),
            certified_effects: Default::default(),
            uncertified_loans: HashMap::new(),
            param_view_stores: HashMap::new(),
            param_exclusive_captures: HashMap::new(),
            param_thread_crossings: HashMap::new(),
            library_fn_names: std::collections::HashSet::new(),
            library_symbols: Vec::new(),
            explicitly_imported_fns: std::collections::HashMap::new(),
            struct_defs: HashMap::new(),
            struct_const_fields: HashMap::new(),
            struct_field_bit_widths: HashMap::new(),
            struct_generic_params: HashMap::new(),
            repr_c_structs: std::collections::HashSet::new(),
            thread_local_types: std::collections::HashSet::new(),
            repr_c_unions: std::collections::HashSet::new(),
            repr_c_packed: std::collections::HashSet::new(),
            repr_c_alignments: HashMap::new(),
            flexible_array_structs: std::collections::HashSet::new(),
            derived_traits: HashMap::new(),
            serialization_derives: HashMap::new(),
            trait_impls: HashMap::new(),
            generic_trait_impls: Vec::new(),
            trait_impl_targets: HashMap::new(),
            generic_bounds: HashMap::new(),
            checking_call_argument: false,
            allowing_variadic_buffer_binding: false,
            borrowed_dyn_arguments: Vec::new(),
            shared_reference_arguments: HashSet::new(),
            generic_dyn_vtables: HashMap::new(),
            address_taken_functions: BTreeSet::new(),
            function_value_uses: Vec::new(),
            closure_values: Vec::new(),
            bound_method_calls: HashMap::new(),
            consuming_bound_calls: std::collections::HashSet::new(),
            bounded_trait_calls: std::collections::HashSet::new(),
            exclusive_bound_calls: std::collections::HashSet::new(),
            associated_trait_calls: std::collections::HashSet::new(),
            associated_impl_methods: Vec::new(),
            bound_checked_monos: HashSet::new(),
            annotation_binders: HashMap::new(),
            trait_method_slots: HashMap::new(),
            trait_method_signatures: HashMap::new(),
            current_fn_name_override: None,
            current_module_path: None,
            monomorphizations: Vec::new(),
            fn_value_layouts: HashMap::new(),
            specialization_identities: HashMap::new(),
            impl_generic_params: HashMap::new(),
            method_impl_targets: HashMap::new(),
            contextual_expected_types: Default::default(),
            match_expected_types: HashMap::new(),
            qo_argument_spans: HashMap::new(),
            qo_prechecked_arguments: HashMap::new(),
            qo_closure_arguments: HashMap::new(),
            type_aliases: std::collections::HashMap::new(),
            fn_param_names: HashMap::new(),
            source_function_symbols: std::collections::HashSet::new(),
            ownership_signature_index: HashMap::new(),
            explicit_shared_receiver_methods: std::collections::HashSet::new(),
            private_inherent_methods: HashMap::new(),
            explicit_exclusive_receiver_methods: std::collections::HashSet::new(),
            consuming_receiver_methods: std::collections::HashSet::new(),
            contiguous_element_contracts: HashMap::new(),
            pending_contiguous_value_reads: Vec::new(),
            borrow_specialization: HashMap::new(),
            closed_program_cache: std::cell::Cell::new(None),
            closed_targets_cache: std::cell::RefCell::new(HashMap::new()),
            arithmetic: ArithmeticFacts::default(),
            power: PowerFacts::default(),
            values: value_sites::ValueFacts::default(),
            place_write_target_span: None,
            deref_callee_span: None,
            annotation_positions: std::cell::RefCell::new((0, HashMap::new())),
            discarded_match_span: None,
            exported_symbols: HashMap::new(),
            foreign_globals: HashMap::new(),
        }
    }

    pub fn set_library_fns(&mut self, names: std::collections::HashSet<String>) {
        self.library_fn_names = names;
    }

    pub fn set_library_char_ranges(&mut self, ranges: Vec<std::ops::Range<usize>>) {
        self.library_char_ranges = ranges;
    }

    /// Compose callee parameter effects into callers to a fixed point: an
    /// argument rooted at a caller parameter inherits the callee's write
    /// through a reference for that slot, a callee's global writes are the
    /// caller's, and a callee with unmodeled effects (or no source summary)
    /// marks its callers `callee_unmodeled`. Each caller instance composes
    /// the concrete specializations its own call sites resolved to, with
    /// argument places typed under its substitution; a call whose target or
    /// arguments are unresolved leaves the caller `callee_unmodeled`.
    fn compose_parameter_effects<F>(
        &self,
        graph: &mut [OwnershipCallable],
        checkpoint: &mut F,
    ) -> Result<(), crate::cancel::Cancelled>
    where
        F: FnMut() -> Result<(), crate::cancel::Cancelled>,
    {
        let by_id: std::collections::BTreeMap<OwnershipCallableId, usize> = graph
            .iter()
            .enumerate()
            .map(|(index, callable)| (callable.id.clone(), index))
            .collect();
        let closure_parameters: std::collections::BTreeMap<(usize, usize), &Vec<String>> = self
            .closure_values
            .iter()
            .map(|closure| (closure.span, &closure.params))
            .collect();
        // Every round only adds facts to finite per-callable sets, so the
        // iteration reaches a fixed point; recursion through permuted
        // arguments may take one round per parameter slot.
        loop {
            checkpoint()?;
            let mut changed = false;
            for caller in 0..graph.len() {
                let mut inherited = Vec::new();
                let mut returned_borrows = Vec::new();
                let mut returned_values = Vec::new();
                let no_returns = places::ReturnedCalls::new();
                let returned = self
                    .ownership_returned_calls
                    .get(&graph[caller].id.callable)
                    .unwrap_or(&no_returns);
                let mut callee_unmodeled = false;
                let mut callee_writes_globals = false;
                let mut closure_inherited: Vec<((usize, usize), usize)> = Vec::new();
                for site in &graph[caller].calls {
                    let callees: Vec<Option<OwnershipParameterEffects>> = match &site.target {
                        OwnershipCallTarget::Direct(id) => {
                            vec![by_id
                                .get(id)
                                .and_then(|index| graph[*index].parameter_effects.clone())]
                        }
                        // A closed call composes every implementation. A
                        // closure target writes through its own reference
                        // parameters and inherits its creator's flags.
                        OwnershipCallTarget::Closed { callees, closures } => callees
                            .iter()
                            .map(|id| {
                                by_id
                                    .get(id)
                                    .and_then(|index| graph[*index].parameter_effects.clone())
                            })
                            .chain(closures.iter().map(|closure| {
                                let instances: Vec<&OwnershipCallable> = if closure.every_instance {
                                    graph
                                        .iter()
                                        .filter(|node| node.id.callable == closure.creator.callable)
                                        .collect()
                                } else {
                                    vec![&graph[*by_id.get(&closure.creator)?]]
                                };
                                if instances.is_empty() {
                                    return None;
                                }
                                let mut united = OwnershipParameterEffects::default();
                                for creator in instances {
                                    let flags = creator.parameter_effects.as_ref()?;
                                    if let Some(writes) = creator.closure_writes.get(&closure.span) {
                                        united.written_through_reference.extend(writes);
                                    }
                                    united.writes_globals |= flags.writes_globals;
                                    united.unmodeled += flags.unmodeled;
                                    united.callee_unmodeled |= flags.callee_unmodeled;
                                }
                                Some(united)
                            }))
                            .collect(),
                        OwnershipCallTarget::Unresolved(_) => vec![None],
                        // Indirect, foreign and format calls are counted in the
                        // caller's own `unmodeled`; a bodiless callable's
                        // placeholder site has no callee.
                        OwnershipCallTarget::Opaque | OwnershipCallTarget::Unavailable => {
                            continue;
                        }
                    };
                    for callee_effects in callees {
                    let (Some(callee_effects), Some(arguments)) = (callee_effects, &site.arguments)
                    else {
                        callee_unmodeled = true;
                        continue;
                    };
                    callee_unmodeled |=
                        callee_effects.unmodeled > 0 || callee_effects.callee_unmodeled;
                    callee_writes_globals |= callee_effects.writes_globals;
                    for actual in &arguments.actuals {
                        let (Some(slot), OwnershipArgumentValue::Place(place)) =
                            (actual.parameter_slot, &actual.value)
                        else {
                            continue;
                        };
                        // Only an argument that is itself a reference into the
                        // caller's memory carries the callee's write back: a
                        // borrow of a by-value parameter changes the callee's
                        // own copy.
                        // A raw pointer argument points into memory the
                        // caller can reach as well.
                        let through_reference = matches!(
                            place.root.ty,
                            Some(TypeKind::Ref { .. } | TypeKind::MutRef { .. } | TypeKind::RawPtr { .. })
                        ) || place.projections.iter().any(|projection| {
                            matches!(projection, OwnershipProjection::Deref { .. })
                        });
                        let own = match place.root.storage {
                            OwnershipPlaceStorage::Parameter(own) => own,
                            // A parameter of a closure this caller creates:
                            // the write belongs to that closure's summary.
                            OwnershipPlaceStorage::ClosureParameter => {
                                let binding = &place.root.binding;
                                let key = (binding.span.start, binding.span.end);
                                if through_reference
                                    && callee_effects.written_through_reference.contains(&slot)
                                    && let Some(index) = closure_parameters
                                        .get(&key)
                                        .and_then(|params| {
                                            params.iter().position(|name| *name == binding.name)
                                        })
                                {
                                    closure_inherited.push((key, index));
                                }
                                continue;
                            }
                            _ => continue,
                        };
                        if through_reference
                            && callee_effects.written_through_reference.contains(&slot)
                        {
                            inherited.push(own);
                        }
                        // `ret callee(p)` hands out what the callee returns.
                        if returned.contains(&(site.span.start, site.span.end)) {
                            if callee_effects.returned_borrow.contains(&slot) {
                                returned_borrows.push(own);
                            }
                            if callee_effects.returned.contains(&slot) {
                                returned_values.push(own);
                            }
                        }
                    }
                    }
                }
                for (key, index) in closure_inherited {
                    changed |= graph[caller].closure_writes.entry(key).or_default().insert(index);
                }
                let Some(effects) = graph[caller].parameter_effects.as_mut() else {
                    continue;
                };
                for slot in inherited {
                    changed |= effects.written.insert(slot);
                    changed |= effects.written_through_reference.insert(slot);
                }
                for slot in returned_borrows {
                    changed |= effects.returned_borrow.insert(slot);
                }
                for slot in returned_values {
                    changed |= effects.returned.insert(slot);
                }
                if callee_unmodeled && !effects.callee_unmodeled {
                    effects.callee_unmodeled = true;
                    changed = true;
                }
                if callee_writes_globals && !effects.writes_globals {
                    effects.writes_globals = true;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        Ok(())
    }

    /// Whether `symbol` is the prelude-selected runtime `panic` declaration.
    pub(super) fn is_runtime_panic(&self, symbol: &Symbol) -> bool {
        symbol.kind == SymbolKind::Function && self.runtime_panic_span == Some(symbol.span)
    }

    pub fn set_source_files(&mut self, files: Vec<SourceFile>) {
        self.source_files = files;
    }

    pub fn set_namespaced_paths(&mut self, paths: std::collections::HashSet<String>) {
        self.namespaced_paths = paths;
    }

    pub fn set_certified_effects(&mut self, effects: crate::bytecode::CertifiedEffects) {
        self.certified_effects = effects;
    }

    /// Parameter effects of a bodiless callable whose QZI body carries a
    /// verified ownership record. Register slots map to source parameters
    /// through the callable's value layout; any disagreement between the two
    /// (or a variadic or generic callable) leaves the callable unmodeled.
    fn certified_parameter_effects(
        &self,
        callable: &OwnershipCallable,
    ) -> Option<OwnershipParameterEffects> {
        use crate::bytecode::effects::slot_bit;
        if callable.signature.has_body || !callable.id.type_arguments.is_empty() {
            return None;
        }
        let record = self.certified_effects.get(&callable.id.callable)?;
        let layout = self.fn_value_layouts.get(&callable.id.callable)?;
        if layout.variadic_element.is_some() {
            return None;
        }
        let mut slots = Vec::new();
        if layout.result.layout.slot_count().unwrap_or(1) > 1 {
            slots.push(None);
        }
        for (index, parameter) in layout.params.iter().enumerate() {
            for _ in 0..parameter.layout.slot_count().unwrap_or(1) {
                slots.push(Some(index));
            }
        }
        if slots.len() != usize::from(record.param_count) {
            return None;
        }
        let parameters = |set: u64| -> std::collections::BTreeSet<usize> {
            slots
                .iter()
                .enumerate()
                .filter(|(slot, _)| set & slot_bit(*slot) != 0)
                .filter_map(|(_, parameter)| *parameter)
                .collect()
        };
        let written = parameters(record.writes_through);
        let returned = parameters(record.returned);
        let borrowed_result = matches!(
            callable.signature.result,
            OwnershipResult::Value(
                OwnershipCapability::SharedBorrow | OwnershipCapability::ExclusiveBorrow
            )
        );
        Some(OwnershipParameterEffects {
            read: parameters(record.reads),
            written: written.clone(),
            written_through_reference: written,
            returned_borrow: if borrowed_result { returned.clone() } else { Default::default() },
            returned: if borrowed_result { Default::default() } else { returned },
            // Records describe parameter slots only, so a global write cannot
            // be ruled out.
            writes_globals: true,
            // Stores of parameter-derived values (escapes) and uses by unknown
            // code have no source-level counterpart yet.
            unmodeled: usize::from(record.stored != 0) + usize::from(!record.is_complete()),
            // Moves, borrows and captures are source facts a record does not
            // carry; the capabilities in the callable's signature govern them.
            ..Default::default()
        })
    }

    /// Whether `span` lies in the built-in prelude, whose generic containers
    /// read their elements out of raw storage through intrinsics.
    pub(super) fn is_prelude_span(&self, span: Span) -> bool {
        static ROOT: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
        let Some(root) = ROOT.get_or_init(|| crate::loader::find_builtin_prelude_root()?.canonicalize().ok()) else {
            return false;
        };
        self.is_library_span(span)
            && self.source_files.iter().find(|file| file.contains(span)).is_some_and(|file| {
                std::path::Path::new(&file.path).canonicalize().is_ok_and(|path| path.starts_with(root))
            })
    }

    /// Whether `span` lies in the standard library or the prelude (not in a
    /// dependency package): their storage-only `free` hooks (`String`,
    /// `Array`) never read borrowed data.
    pub(super) fn is_standard_library_span(&self, span: Span) -> bool {
        self.is_library_span(span) && self.is_standard_library_file_span(span)
    }

    /// Whether `span` lies in a file of the standard library or prelude
    /// checkout, also when std itself is the project being built
    /// (`qz test` in `std/`).
    pub(super) fn is_standard_library_file_span(&self, span: Span) -> bool {
        static ROOTS: std::sync::OnceLock<Vec<std::path::PathBuf>> = std::sync::OnceLock::new();
        let roots = ROOTS.get_or_init(|| {
            [crate::loader::find_builtin_std_root(), crate::loader::find_builtin_prelude_root()]
                .into_iter()
                .flatten()
                .filter_map(|root| root.canonicalize().ok())
                .collect()
        });
        self.source_files.iter().find(|file| file.contains(span)).is_some_and(|file| {
            std::path::Path::new(&file.path)
                .canonicalize()
                .is_ok_and(|path| roots.iter().any(|root| path.starts_with(root)))
        })
    }

    pub(super) fn is_library_span(&self, span: Span) -> bool {
        self.library_char_ranges
            .iter()
            .any(|r| r.contains(&span.start))
    }

    /// Whether both spans lie in the same source file (always true for a
    /// single anonymous source).
    /// D-042: a call of an inherent method declared without `pub` from
    /// another source file is an error, like a private function. Generated
    /// code (spans outside every source file) and the cleanup that runs a
    /// `free` hook (emitted by codegen, never annotated) are not calls here.
    fn check_private_method_access(&mut self) {
        if self.private_inherent_methods.is_empty() || self.source_files.is_empty() {
            return;
        }
        let mut seen = HashSet::new();
        let mut violations = Vec::new();
        for annotation in &self.annotated_exprs {
            let Some(name) = annotation.declared_fn() else {
                continue;
            };
            let Some(declared) = self.private_inherent_methods.get(name) else {
                continue;
            };
            let Some(call_file) = self.source_files.iter().position(|file| file.contains(annotation.span)) else {
                continue;
            };
            if self.source_files[call_file].contains(*declared)
                || !seen.insert((annotation.span.start, annotation.span.end))
            {
                continue;
            }
            violations.push((annotation.binding_span.unwrap_or(annotation.span), name.to_string()));
        }
        for (span, name) in violations {
            self.report_private_method(span, &name);
        }
    }

    fn report_private_method(&mut self, span: Span, name: &str) {
        self.push_error(
            span,
            "S04",
            format!("method `{name}` is private to its file; declare it `pub fn` to call it from another file"),
        );
    }

    /// D-042 for a call that names the method directly (`Type.make()`),
    /// which carries no resolved-function annotation.
    pub(super) fn check_private_associated_call(&mut self, name: &str, span: Span) {
        let Some(declared) = self.private_inherent_methods.get(name).copied() else {
            return;
        };
        if let Some(file) = self.source_files.iter().find(|file| file.contains(span))
            && !file.contains(declared)
        {
            self.report_private_method(span, name);
        }
    }

    pub(super) fn same_source_file(&self, left: Span, right: Span) -> bool {
        if self.source_files.is_empty() {
            return true;
        }
        self.source_files
            .iter()
            .find(|file| file.contains(left))
            .is_some_and(|file| file.contains(right))
    }

    pub(super) fn describe_span(&self, span: Span) -> String {
        self.source_files
            .iter()
            .find(|file| file.contains(span))
            .map(|file| file.label(span))
            .unwrap_or_else(|| format!("{}:{}", span.line, span.col))
    }

    /// Derive the module name for a source file path, matching the loader's
    /// `path_module_name`: `bar.qz` → `bar`, `mod.qz` → parent dir name.
    pub(super) fn module_name_for_path(&self, path: &str) -> Option<String> {
        let p = std::path::Path::new(path);
        let stem = p.file_stem().and_then(|s| s.to_str())?;
        if stem == "mod" {
            p.parent()
                .and_then(|parent| parent.file_name())
                .and_then(|s| s.to_str())
                .map(|s| s.to_string())
        } else {
            Some(stem.to_string())
        }
    }

    /// Return the module path for the source file containing `span`, if that
    /// file is marked as namespaced.
    pub(super) fn module_path_for_span(&self, span: Span) -> Option<String> {
        let file = self.source_files.iter().find(|file| file.contains(span))?;
        if !self.namespaced_paths.contains(&file.path) {
            return None;
        }
        file.module_name
            .clone()
            .or_else(|| self.module_name_for_path(&file.path))
    }

    pub fn set_library_symbols(&mut self, symbols: Vec<(String, Symbol)>) {
        self.library_symbols = symbols;
    }

    /// Analyze a program using the normal, non-cancellable compiler API.
    pub fn analyze_program(&mut self, program: &Program) -> SemanticReport {
        self.analyze_program_with_checkpoint(program, || Ok(()))
            .expect("an infallible semantic-analysis checkpoint cannot cancel")
    }

    /// Analyze a program while polling a cooperative cancellation token at
    /// pass, top-level-item, and reachable-statement boundaries.
    ///
    /// The returned [`crate::cancel::Cancelled`] is an operational result, not
    /// a source diagnostic. Callers must discard the partially populated
    /// analyzer rather than publishing a partial semantic report.
    pub fn analyze_program_cancellable(
        &mut self,
        program: &Program,
        cancellation: &crate::cancel::CancellationToken,
    ) -> Result<SemanticReport, crate::cancel::Cancelled> {
        self.analyze_program_with_checkpoint(program, || cancellation.check())
    }

    /// Establish the declaration environment before checks that inspect function bodies.
    fn prepare_declarations(
        &mut self,
        program: &Program,
        checkpoint: &mut dyn FnMut() -> Result<(), crate::cancel::Cancelled>,
    ) -> Result<(), crate::cancel::Cancelled> {
        checkpoint()?;
        self.reset_state();
        self.validate_panic_handler_count(program);
        checkpoint()?;

        // Pass 1: gather top-level declarations and imports.
        for item in &program.items {
            checkpoint()?;
            self.declare_top_level_item(item);
        }
        self.register_source_type_bindings(program, checkpoint)?;
        self.canonicalize_source_aliases(program, checkpoint)?;
        self.validate_runtime_string(program, checkpoint)?;
        // Implicit impl binders are unresolved target names, not concrete
        // declared types/aliases. Resolve this after all forward declarations.
        self.impl_generic_params = self
            .impl_generic_params
            .iter()
            .map(|(name, params)| {
                (
                    name.clone(),
                    self.impl_parameters_for_target(
                        name.rsplit_once('.')
                            .map_or(name.as_str(), |(target, _)| target),
                        params,
                    ),
                )
            })
            .collect();
        self.resolve_trait_impl_binders();
        self.canonicalize_declaration_types(program, checkpoint)?;
        self.mark_format_templates();
        self.validate_source_type_visibility(program, checkpoint)?;
        // Validate declaration types before any layout or ownership consumer.
        for item in &program.items {
            checkpoint()?;
            self.validate_declaration_aliases(item, &[], checkpoint)?;
        }
        self.validate_derived_codec_fields(program);
        self.ownership_signature_index = self
            .derive_callable_ownership_summaries(&self.build_symbol_table())
            .into_iter()
            .map(|summary| (summary.callable.clone(), summary))
            .collect();
        checkpoint()?;

        // Module constants first: functions may use them before their line.
        self.evaluate_module_constants(program);

        Ok(())
    }

    fn analyze_program_with_checkpoint(
        &mut self,
        program: &Program,
        mut checkpoint: impl FnMut() -> Result<(), crate::cancel::Cancelled>,
    ) -> Result<SemanticReport, crate::cancel::Cancelled> {
        self.prepare_declarations(program, &mut checkpoint)?;

        // Pass 2: type checking + usage tracking + initialization checks + annotations.
        for item in &program.items {
            checkpoint()?;
            self.type_check_item(item, &mut checkpoint)?;
        }
        // D-032: constants whose values need function calls, evaluated with
        // the checked bodies' types.
        checkpoint()?;
        self.evaluate_compile_time_constants(program);

        // Instantiations must satisfy the bounds of their generic parameters,
        // and keep the concrete trait methods they call.
        self.check_generic_bound_instantiations();
        self.check_bounded_declarations_and_types();
        self.check_private_method_access();
        self.link_target_variants();

        // A direct source call may end a temporary loan only after every
        // resolved callee in its source call graph has the same property.
        // QZI and other opaque boundaries stay outside this source-only proof.
        self.refresh_source_ownership_effects();

        self.reject_wide_constants();

        // Pass 3: unused symbol/import analysis.
        checkpoint()?;
        self.run_unused_pass();

        // Pass 4: dead code detection (reachability).
        checkpoint()?;
        self.run_dead_code_pass(program);

        // Pass 5: tree-shaking — find functions not reachable from main.
        checkpoint()?;
        self.run_tree_shake_pass(program, &mut checkpoint)?;

        // Pass 6: optimization hints.
        checkpoint()?;
        self.run_inline_candidate_pass(program, &mut checkpoint)?;
        checkpoint()?;
        self.run_exhaustiveness_pass(&mut checkpoint)?;
        checkpoint()?;
        self.run_import_optimization_pass();
        checkpoint()?;
        self.run_lazy_import_pass(&mut checkpoint)?;

        // Compose source result dependencies before checking lexical loans.
        self.derive_result_retention(program, &mut checkpoint)?;
        for (type_name, method, span, result) in self.associated_impl_methods.clone() {
            // A result type that cannot hold a view cannot borrow anything.
            if !self.bc_may_hold_borrowed_views(&result) {
                continue;
            }
            let suffix = format!(".{type_name}.{method}");
            let exact = format!("{type_name}.{method}");
            let retains = self.result_retention.iter().any(|(name, slots)| {
                (*name == exact || name.ends_with(&suffix)) && !slots.is_empty()
            });
            if retains {
                self.push_error(
                    span,
                    "S10",
                    format!("`{exact}` implements an @associated trait method, so its result must not borrow from its arguments; return owned values"),
                );
            }
        }
        self.record_ownership_argument_places(program, &mut checkpoint)?;
        let source_control_flow = self.record_ownership_control_flow(program, &mut checkpoint)?;

        // Pass 7: borrow / move checker.
        checkpoint()?;
        self.run_borrow_check_pass(program);

        let mut callable_ownership_summaries = self
            .ownership_signature_index
            .values()
            .cloned()
            .collect::<Vec<_>>();
        callable_ownership_summaries.sort_by(|left, right| left.callable.cmp(&right.callable));
        let callable_ownership_body_effects =
            self.derive_callable_ownership_body_effects(&callable_ownership_summaries);
        let mut ownership_call_graph =
            self.build_ownership_call_graph(&callable_ownership_summaries, &mut checkpoint)?;
        let closure_parameters: std::collections::BTreeMap<(usize, usize), &Vec<String>> = self
            .closure_values
            .iter()
            .map(|closure| (closure.span, &closure.params))
            .collect();
        for callable in &mut ownership_call_graph {
            checkpoint()?;
            callable.control_flow = source_control_flow.get(&callable.id.callable).cloned();
            if let Some(control_flow) = callable.control_flow.as_deref() {
                callable.closure_writes = control_flow.closure_parameter_writes(&closure_parameters);
            }
            callable.parameter_effects = match callable.control_flow.as_deref() {
                Some(control_flow) => Some(control_flow.parameter_effects()),
                None if self.pure_value_intrinsics.contains(&callable.id.callable) => {
                    // Reads every argument; writes, returns and stores nothing
                    // of the caller's.
                    Some(OwnershipParameterEffects {
                        read: (0..callable.signature.parameters.len()).collect(),
                        ..Default::default()
                    })
                }
                None => self.certified_parameter_effects(callable),
            };
        }
        self.compose_parameter_effects(&mut ownership_call_graph, &mut checkpoint)?;
        // Source discovery retains binding context that symbolic mono spellings
        // lose. Its concrete identities may disambiguate emission dependencies,
        // while injected cleanup/intrinsic mono roots remain available too.
        let mut concrete_specializations = ownership_call_graph
            .iter()
            .map(|node| node.id.clone())
            .collect::<BTreeSet<_>>();

        concrete_specializations.extend(self.concrete_specialization_ids.iter().cloned());
        // Preserve emitted names, but concrete substitutions must contain their
        // resolved types. T -> alias T is concrete here, whereas an unproven
        // helper's T -> T still denotes its lexical template atom.
        let normalized_arguments = self
            .monomorphizations
            .iter()
            .map(|mono| {
                concrete_specializations
                    .contains(&self.ownership_callable_id(&mono.fn_name, &mono.type_args))
                    .then(|| {
                        mono.type_args
                            .iter()
                            .map(|ty| self.resolve_type_aliases(ty))
                            .collect::<Vec<_>>()
                    })
            })
            .collect::<Vec<_>>();
        for (mono, normalized) in self.monomorphizations.iter_mut().zip(normalized_arguments) {
            if let Some(arguments) = normalized {
                mono.type_args = arguments;
            }
        }

        // Generic method bodies are checked once against their declared type
        // parameters. Close that template call graph over every concrete call
        // site before handing the report to code generation, otherwise a
        // specialization such as `Array.index<str>` can call a missing
        // `Array.get<str>` chunk.
        checkpoint()?;
        self.close_monomorphization_dependencies(&mut concrete_specializations, &mut checkpoint)?;
        // Bounded calls inside specializations the closure created need their
        // concrete trait methods, which may be further specializations.
        while !self.unbounded_specializations && self.check_generic_bound_instantiations() {
            self.close_monomorphization_dependencies(&mut concrete_specializations, &mut checkpoint)?;
        }
        self.validate_contiguous_value_read_specializations(
            &concrete_specializations,
            &mut checkpoint,
        )?;
        self.validate_borrow_specializations(program, &concrete_specializations, &mut checkpoint)?;

        self.validate_display_specializations(&concrete_specializations, &mut checkpoint)?;
        self.validate_arithmetic_specializations(&concrete_specializations, &mut checkpoint)?;
        self.validate_power_specializations(&concrete_specializations, &mut checkpoint)?;
        self.validate_value_specializations(&concrete_specializations, &mut checkpoint)?;

        // A successful analysis must leave no representation-less inference
        // sentinels for code generation. Error recovery may still use them
        // when another diagnostic has already made the program non-buildable.
        if self.errors.is_empty()
            && let Some(annotation) = self.annotated_exprs.iter().find(|annotation| {
                annotation
                    .ty
                    .as_ref()
                    .is_some_and(typecheck::type_contains_error)
            })
        {
            self.errors.push(SemanticError {
                code: "S14",
                message: "cannot infer a complete runtime type; add an explicit type annotation"
                    .to_string(),
                span: annotation.span,
            });
        }

        // The checks around an expression compare its type, so one without a
        // type passes all of them (`[]` did, plan C20mf). Only a source that
        // is analyzed without the modules it imports may have such.
        if self.errors.is_empty() && !self.source_files.is_empty() {
            let untyped = std::mem::take(&mut self.untyped_exprs);
            if let Some(span) = untyped.into_iter().find(|span| {
                self.latest_annotation(*span).is_none_or(|annotation| annotation.ty.is_none())
            }) {
                self.push_error(
                    span,
                    "S14",
                    "cannot tell the type of this expression; add an explicit type annotation".to_string(),
                );
            }
        }

        self.flush_alias_resolution_errors();
        let symbol_table = self.build_symbol_table();
        let used_imports_vec: Vec<String> = self.used_import_paths.iter().cloned().collect();
        let used_imports_map = self.build_import_usage_map(&symbol_table, true);
        let unused_imports_vec: Vec<String> = self.unused_import_paths.iter().cloned().collect();

        let annotated_exprs = std::mem::take(&mut self.annotated_exprs);
        *self.annotation_positions.borrow_mut() = (0, HashMap::new());
        let binding_declarations = std::mem::take(&mut self.binding_declarations);
        let binding_imports = std::mem::take(&mut self.binding_imports);
        let constant_evaluations = std::mem::take(&mut self.constant_evaluations);
        let inline_candidates = std::mem::take(&mut self.inline_candidates);
        let math_optimizations = std::mem::take(&mut self.math_optimizations);
        let lazy_import_hints = std::mem::take(&mut self.lazy_import_hints);
        let dead_functions: Vec<String> = self.unreachable_functions.iter().cloned().collect();
        let mut serialization_derives = self.serialization_derives.clone();
        for derive in serialization_derives.values_mut() {
            for field in &mut derive.fields {
                field.ty = self.resolve_type_aliases(&field.ty);
            }
        }

        let annotated_program = AnnotatedProgram {
            span: program.span,
            item_count: program.items.len(),
            expr_annotations: annotated_exprs.clone(),
            constant_evaluations: constant_evaluations.clone(),
        };

        let optimization_hints = OptimizationHints {
            constant_evaluations: constant_evaluations.clone(),
            inline_candidates: inline_candidates.clone(),
            removable_imports: unused_imports_vec.clone(),
            exhaustiveness_checks: self.exhaustiveness_checks,
            math_optimizations: math_optimizations.clone(),
            lazy_import_hints: lazy_import_hints.clone(),
            dead_functions: dead_functions.clone(),
        };

        let dependency_graph = self.build_dependency_graph(&mut checkpoint)?;

        checkpoint()?;
        self.flush_alias_resolution_errors();
        Ok(SemanticReport {
            closed_program: self.is_closed_program(),
            checked_string_abi: self.checked_string_abi.clone(),
            type_name_bindings: self.type_name_bindings.clone(),
            errors: std::mem::take(&mut self.errors),
            warnings: std::mem::take(&mut self.warnings),
            suggestions: std::mem::take(&mut self.suggestions),
            used_imports: used_imports_vec,
            used_imports_map,
            unused_imports: unused_imports_vec,
            annotated_exprs,
            terminal_statements: std::mem::take(&mut self.terminal_statements),
            match_pattern_tags: std::mem::take(&mut self.match_pattern_tags),
            binding_declarations,
            binding_imports,
            annotated_program,
            symbol_table,
            callable_ownership_summaries,
            callable_ownership_body_effects,
            ownership_call_graph,
            source_result_retention: self.result_retention.clone(),
            impl_generic_params: self.impl_generic_params.clone(),
            contiguous_element_contracts: self.contiguous_element_contracts.clone(),
            constant_evaluations,
            inline_candidates,
            optimization_hints,
            dependency_graph,
            exhaustiveness_checks: self.exhaustiveness_checks,
            non_exhaustive_matches: std::mem::take(&mut self.non_exhaustive_matches),
            lazy_import_hints,
            dead_functions,
            struct_defs: self.struct_defs.clone(),
            struct_sizes: self
                .struct_defs
                .iter()
                .map(|(name, fields)| {
                    let size = if self.repr_c_structs.contains(name) {
                        ffi_aggregate_layout(
                            fields,
                            self.struct_field_bit_widths
                                .get(name)
                                .map(Vec::as_slice)
                                .unwrap_or(&[]),
                            &self.type_aliases,
                            self.repr_c_unions.contains(name),
                            self.repr_c_packed.contains(name),
                            self.repr_c_alignments.get(name).copied(),
                        )
                        .size
                    } else {
                        fields.iter().map(|(_, ty)| self.plain_field_slots(ty) * 8).sum()
                    };
                    (name.clone(), size)
                })
                .collect(),
            struct_field_offsets: self
                .struct_defs
                .iter()
                .map(|(name, fields)| {
                    let offsets = if self.repr_c_structs.contains(name) {
                        ffi_aggregate_layout(
                            fields,
                            self.struct_field_bit_widths
                                .get(name)
                                .map(Vec::as_slice)
                                .unwrap_or(&[]),
                            &self.type_aliases,
                            self.repr_c_unions.contains(name),
                            self.repr_c_packed.contains(name),
                            self.repr_c_alignments.get(name).copied(),
                        )
                        .offsets
                    } else {
                        fields
                            .iter()
                            .scan(0usize, |offset, (fname, ty)| {
                                let at = *offset;
                                *offset += self.plain_field_slots(ty) * 8;
                                Some((fname.clone(), at))
                            })
                            .collect()
                    };
                    (name.clone(), offsets)
                })
                .collect(),
            bit_field_layouts: self
                .struct_defs
                .iter()
                .filter(|(name, _)| self.repr_c_structs.contains(*name))
                .map(|(name, fields)| {
                    let layout = ffi_aggregate_layout(
                        fields,
                        self.struct_field_bit_widths
                            .get(name)
                            .map(Vec::as_slice)
                            .unwrap_or(&[]),
                        &self.type_aliases,
                        self.repr_c_unions.contains(name),
                        self.repr_c_packed.contains(name),
                        self.repr_c_alignments.get(name).copied(),
                    );
                    (name.clone(), layout.bit_fields)
                })
                .collect(),
            struct_alignments: self
                .struct_defs
                .iter()
                .map(|(name, fields)| {
                    let align = if self.repr_c_structs.contains(name) {
                        ffi_aggregate_layout(
                            fields,
                            self.struct_field_bit_widths
                                .get(name)
                                .map(Vec::as_slice)
                                .unwrap_or(&[]),
                            &self.type_aliases,
                            self.repr_c_unions.contains(name),
                            self.repr_c_packed.contains(name),
                            self.repr_c_alignments.get(name).copied(),
                        )
                        .align
                    } else {
                        8
                    };
                    (name.clone(), align)
                })
                .collect(),
            trait_impls: self.trait_impls.clone(),
            trait_method_slots: self.trait_method_slots.clone(),
            trait_method_signatures: self.trait_method_signatures.clone(),
            enum_payloads: self
                .enums
                .iter()
                .map(|(name, info)| {
                    let generic_params = self
                        .struct_generic_params
                        .get(name)
                        .cloned()
                        .or_else(|| self.resolve_symbol(name).map(|symbol| symbol.generic_params))
                        .unwrap_or_default();
                    let param = |index: usize| TypeKind::Named {
                        name: generic_params.get(index).cloned().unwrap_or_default(),
                        type_args: Vec::new(),
                    };
                    let payloads = info
                        .order
                        .iter()
                        .map(|variant| match (name.as_str(), variant.as_str()) {
                            // The prelude sum types are declared by the analyzer.
                            ("Option", "Some") | ("Result", "Ok") => vec![param(0)],
                            ("Result", "Err") => vec![param(1)],
                            _ => info.variant_fields.get(variant).cloned().unwrap_or_default(),
                        })
                        .collect();
                    (name.clone(), (generic_params, payloads))
                })
                .collect(),
            enum_defs: self
                .enums
                .iter()
                .map(|(k, v)| {
                    let disc_map = v
                        .order
                        .iter()
                        .enumerate()
                        .map(|(i, name)| (name.clone(), i))
                        .collect();
                    (k.clone(), disc_map)
                })
                .collect(),
            explicit_shared_receiver_methods: self.explicit_shared_receiver_methods.clone(),
            explicit_exclusive_receiver_methods: self.explicit_exclusive_receiver_methods.clone(),
            consuming_receiver_methods: self.consuming_receiver_methods.clone(),
            struct_generic_params: self.struct_generic_params.clone(),
            monomorphizations: std::mem::take(&mut self.monomorphizations),
            fn_value_layouts: std::mem::take(&mut self.fn_value_layouts),
            type_aliases: self.type_aliases.clone(),
            fn_param_names: self.fn_param_names.clone(),
            exported_symbols: self.exported_symbols.clone(),
            foreign_globals: self.foreign_globals.clone(),
            repr_c_structs: self.repr_c_structs.clone(),
            repr_c_unions: self.repr_c_unions.clone(),
            flexible_array_structs: self.flexible_array_structs.clone(),
            serialization_derives,
            namespaced_paths: self.namespaced_paths.clone(),
            main_takes_args: self.main_takes_args,
            thread_crossing_items: self.thread_crossing_items(program),
            test_functions: self.test_functions.clone(),
            const_patterns: self.const_patterns.clone(),
            variant_bindings: self.variant_bindings.clone(),
            operator_calls: self.operator_calls.clone(),
            referent_places: self.referent_places.clone(),
            identity_casts: self.identity_casts.clone(),
            library_char_ranges: self.library_char_ranges.clone(),
        })
    }

    /// `param_thread_crossings` per function item span, under the same
    /// names the borrow pass records (`module.name`, `Type.method`).
    fn thread_crossing_items(&self, program: &Program) -> std::collections::BTreeMap<(usize, usize), BTreeSet<usize>> {
        let mut items = std::collections::BTreeMap::new();
        for item in &program.items {
            match &item.node {
                ItemKind::Fn { name, .. } => {
                    let key = self
                        .module_path_for_span(item.span)
                        .map(|module| format!("{module}.{name}"))
                        .unwrap_or_else(|| name.clone());
                    if let Some(slots) = self.param_thread_crossings.get(&key) {
                        items.insert((item.span.start, item.span.end), slots.clone());
                    }
                }
                ItemKind::Impl { for_ty, methods, .. } => {
                    let type_name = declare::type_kind_base_name(&for_ty.node);
                    for method in methods {
                        if let ItemKind::Fn { name, .. } = &method.node
                            && let Some(slots) = self.param_thread_crossings.get(&format!("{type_name}.{name}"))
                        {
                            items.insert((method.span.start, method.span.end), slots.clone());
                        }
                    }
                }
                _ => {}
            }
        }
        items
    }

    fn validate_panic_handler_count(&mut self, program: &Program) {
        let mut first: Option<Span> = None;
        for item in &program.items {
            let ItemKind::Fn { attributes, .. } = &item.node else {
                continue;
            };
            if !item_should_include(attributes)
                || !attributes
                    .iter()
                    .any(|attribute| attribute.name == "panic_handler")
            {
                continue;
            }
            if let Some(previous) = first {
                self.push_error(
                    item.span,
                    "S13",
                    format!(
                        "only one @panic_handler is allowed (previous handler at {})",
                        self.describe_span(previous)
                    ),
                );
            } else {
                first = Some(item.span);
            }
        }
    }

    fn reset_state(&mut self) {
        self.scopes.clear();
        self.scopes.push(HashMap::new());
        self.finished_scopes.clear();

        self.errors.clear();
        self.checked_string_abi = None;
        self.runtime_panic_span = None;
        self.runtime_panic_name = None;
        self.type_name_bindings.clear();
        self.source_type_contexts = type_context::SourceTypeContexts::default();
        self.pending_type_imports.clear();
        self.display_requirements.clear();
        self.display_requirement_bytes = 0;
        self.alias_resolution_errors.get_mut().clear();
        self.symbolic_specialization_names.clear();
        self.concrete_specialization_ids.clear();
        self.warnings.clear();
        self.suggestions.clear();
        self.used_import_paths.clear();
        self.unused_import_paths.clear();
        self.annotated_exprs.clear();
        *self.annotation_positions.borrow_mut() = (0, HashMap::new());
        self.binding_declarations.clear();
        self.binding_imports.clear();
        self.constant_evaluations.clear();
        self.wide_constants.clear();
        self.untyped_shifts.clear();
        self.deferred_module_constants.clear();
        self.compile_time_functions.clear();
        self.inline_candidates.clear();
        self.enums.clear();
        self.match_candidates.clear();
        self.non_exhaustive_matches.clear();
        self.exhaustiveness_checks = 0;
        self.dependency_edges.clear();
        self.call_dependencies.clear();
        self.result_retention.clear();
        self.specialized_result_retention.clear();
        self.fresh_result_intrinsics.clear();
        self.retention_intrinsics.clear();
        self.pure_value_intrinsics.clear();
        self.retention_annotation_index.clear();
        self.source_call_effects.clear();
        self.indirect_call_types.clear();
        self.dynamic_call_sites.clear();
        self.method_call_effects.clear();
        self.inert_method_calls.clear();
        self.format_method_calls.clear();
        self.typed_inert_candidates.clear();
        self.unsafe_bodies.clear();
        self.text_made_from.clear();
        self.typed_inert_calls.clear();
        self.uncertified_loans.clear();
        self.param_view_stores.clear();
        self.param_exclusive_captures.clear();
        self.param_thread_crossings.clear();
        self.ownership_call_sites.clear();
        self.ownership_target_places.clear();
        self.ownership_read_places.clear();
        self.ownership_return_places.clear();
        self.ownership_capture_places.clear();
        self.ownership_returned_calls.clear();
        self.called_functions.clear();
        self.call_counts.clear();
        self.current_function.clear();
        self.current_return_type = None;
        self.current_generic_params.clear();
        self.math_optimizations.clear();
        self.lazy_import_accesses.clear();
        self.lazy_import_hints.clear();
        self.unreachable_functions.clear();
        self.unsafe_depth = 0;
        self.loop_depth = 0;
        self.initialization_loops.clear();
        self.initialization_condition = None;
        self.initialization_reachable = true;
        self.terminal_statements.clear();
        self.match_pattern_tags.clear();
        self.format_template_literals.clear();
        self.trait_depth = 0;
        self.explicitly_imported_fns.clear(); // HashMap::clear
        self.struct_defs.clear();
        self.struct_const_fields.clear();
        self.struct_field_bit_widths.clear();
        self.struct_generic_params.clear();
        self.derived_traits.clear();
        self.serialization_derives.clear();
        self.trait_impls.clear();
        self.generic_trait_impls.clear();
        self.trait_impl_targets.clear();
        self.generic_bounds.clear();
        self.generic_dyn_vtables.clear();
        self.address_taken_functions.clear();
        self.function_value_uses.clear();
        self.closure_values.clear();
        self.borrowed_dyn_arguments.clear();
        self.shared_reference_arguments.clear();
        self.checking_call_argument = false;
        self.allowing_variadic_buffer_binding = false;
        self.bound_method_calls.clear();
        self.consuming_bound_calls.clear();
        self.bounded_trait_calls.clear();
        self.exclusive_bound_calls.clear();
        self.associated_trait_calls.clear();
        self.associated_impl_methods.clear();
        self.bound_checked_monos.clear();
        self.annotation_binders.clear();
        self.trait_method_slots.clear();
        self.trait_method_signatures.clear();
        self.monomorphizations.clear();
        self.fn_value_layouts.clear();
        self.specialization_identities.clear();
        self.impl_generic_params.clear();
        self.contextual_expected_types.clear();
        self.type_aliases.clear();
        self.fn_param_names.clear();
        self.source_function_symbols.clear();
        self.ownership_signature_index.clear();
        self.explicit_shared_receiver_methods.clear();
        self.private_inherent_methods.clear();
        self.explicit_exclusive_receiver_methods.clear();
        self.consuming_receiver_methods.clear();
        self.contiguous_element_contracts.clear();
        self.pending_contiguous_value_reads.clear();
        self.borrow_specialization.clear();
        self.closed_program_cache.set(None);
        self.closed_targets_cache.borrow_mut().clear();
        self.arithmetic.clear();
        self.power.clear();
        self.values.clear();
        self.place_write_target_span = None;
        self.referent_places.clear();
        self.identity_casts.clear();
        self.accessed_referents.clear();
        self.unbounded_specializations = false;
        self.exported_symbols.clear();
        self.foreign_globals.clear();
        self.repr_c_structs.clear();
        self.repr_c_unions.clear();
        self.repr_c_packed.clear();
        self.repr_c_alignments.clear();
        self.flexible_array_structs.clear();
        self.main_takes_args = false;
        self.test_functions.clear();
        self.current_fn_name_override = None;
        self.current_module_path = None;
        self.init_builtins();
        self.init_library_symbols();
    }

    fn init_builtins(&mut self) {
        let span = Span {
            line: 0,
            col: 0,
            start: 0,
            end: 0,
        };

        let mut option_variants = HashMap::new();
        option_variants.insert("Some".to_string(), 1usize); // arity 1
        option_variants.insert("None".to_string(), 0usize); // arity 0
        self.enums.insert(
            "Option".to_string(),
            EnumInfo {
                variants: option_variants,
                variant_fields: HashMap::new(), // generic T — resolved at call site
                order: vec!["None".to_string(), "Some".to_string()], // None=0, Some=1
            },
        );
        self.struct_generic_params
            .insert("Option".to_string(), vec!["T".to_string()]);

        let mut result_variants = HashMap::new();
        result_variants.insert("Ok".to_string(), 1usize); // arity 1
        result_variants.insert("Err".to_string(), 1usize); // arity 1
        self.enums.insert(
            "Result".to_string(),
            EnumInfo {
                variants: result_variants,
                variant_fields: HashMap::new(), // generic T/E — resolved at call site
                order: vec!["Err".to_string(), "Ok".to_string()], // Err=0, Ok=1
            },
        );
        self.struct_generic_params
            .insert("Result".to_string(), vec!["T".to_string(), "E".to_string()]);

        // `Option[T]`/`Result[T, E]` are Copy when their arguments are
        // (`Option[i32]`, `Option[&T]`), like `P[T]` with `impl Copy for
        // P[T]`; an owning payload keeps them move-only (audit 2026-12-08:
        // matching `Option[&i32]` in a loop counted as a move).
        for type_name in ["Option", "Result"] {
            self.trait_impls
                .entry(type_name.to_string())
                .or_default()
                .insert("Copy".to_string());
        }
        for type_name in &["Option", "Result"] {
            self.declare(
                type_name.to_string(),
                Symbol {
                    kind: SymbolKind::TypeName,
                    span,
                    ty: None,
                    params: vec![],
                    used: true,
                    initialized: true,
                    is_import: false,
                    import_path: None,
                    const_value: None,
                    variadic: false,
                    attributes: Vec::new(),
                    public: true,
                    unsafe_fn: false,
                    generic_params: vec![],
                },
            );
        }

        for ctor in &["Some", "Ok", "Err"] {
            self.declare(
                ctor.to_string(),
                Symbol {
                    kind: SymbolKind::Function,
                    span,
                    ty: Some(TypeKind::Error),
                    params: vec![TypeKind::Error],
                    used: true,
                    initialized: true,
                    is_import: false,
                    import_path: None,
                    const_value: None,
                    variadic: false,
                    attributes: Vec::new(),
                    public: true,
                    unsafe_fn: false,
                    generic_params: vec![],
                },
            );
        }

        self.declare(
            "None".to_string(),
            Symbol {
                kind: SymbolKind::Function,
                span,
                ty: Some(TypeKind::Error),
                params: vec![],
                used: true,
                initialized: true,
                is_import: false,
                import_path: None,
                const_value: None,
                variadic: false,
                attributes: Vec::new(),
                public: true,
                unsafe_fn: false,
                generic_params: vec![],
            },
        );
    }

    fn init_library_symbols(&mut self) {
        for (name, symbol) in self.library_symbols.clone() {
            if self.resolve_symbol(&name).is_none() {
                self.declare(name, symbol);
            }
        }
    }

    /// QZI copies (`name@t<mask>`, see `target_views`) are the same
    /// function on other targets. Callers name the first copy, so it depends
    /// on the others: they stay reachable and its facts cover theirs.
    pub(super) fn target_variant_pairs(&self) -> Vec<(String, String)> {
        let mut pairs: Vec<(String, String)> = self
            .fn_param_names
            .keys()
            .filter(|name| name.contains(target_views::VARIANT_MARKER))
            .map(|name| (target_views::strip_variant_markers(name), name.clone()))
            .filter(|(primary, _)| self.fn_param_names.contains_key(primary))
            .collect();
        pairs.sort();
        pairs
    }

    fn link_target_variants(&mut self) {
        for (primary, variant) in self.target_variant_pairs() {
            self.add_dependency_edge(DependencyKind::Call, &primary, &variant);
        }
    }

    pub(super) fn add_dependency_edge(&mut self, kind: DependencyKind, from: &str, to: &str) {
        let inserted = self
            .dependency_edges
            .insert((kind, from.to_string(), to.to_string()));
        if inserted && kind == DependencyKind::Call {
            self.call_dependencies
                .entry(from.to_string())
                .or_default()
                .insert(to.to_string());
            self.called_functions.insert(to.to_string());
        }
    }

    fn close_monomorphization_dependencies(
        &mut self,
        concrete_specializations: &mut BTreeSet<OwnershipCallableId>,
        checkpoint: &mut impl FnMut() -> Result<(), crate::cancel::Cancelled>,
    ) -> Result<(), crate::cancel::Cancelled> {
        let template_monos: HashMap<String, MonomorphizationInfo> = self
            .monomorphizations
            .iter()
            .cloned()
            .map(|mono| (mono.mangled_name.clone(), mono))
            .collect();
        let mut known_mangled: HashSet<String> = template_monos.keys().cloned().collect();
        let mut pending = self.monomorphizations.clone();
        // A generic function compiled per target class specializes every copy.
        let mut target_variants: HashMap<String, Vec<String>> = HashMap::new();
        for (primary, variant) in self.target_variant_pairs() {
            target_variants.entry(primary).or_default().push(variant);
        }

        while let Some(source) = pending.pop() {
            checkpoint()?;
            if self.unbounded_specializations {
                return Ok(());
            }
            if self
                .symbolic_specialization_names
                .contains(&source.mangled_name)
                && !concrete_specializations
                    .contains(&self.ownership_callable_id(&source.fn_name, &source.type_args))
            {
                continue;
            }
            let source_span = self
                .resolve_symbol(&source.fn_name)
                .map_or(Span::new(0, 0, 0, 0), |symbol| symbol.span);
            let source_params = self.generic_params_for_function(&source.fn_name);
            // A method of an impl for concrete type arguments (`impl
            // It[String]`) binds none of them, one of a partly concrete impl
            // only some (plans C20gq, C20gs).
            let Some(substitution) =
                self.bc_specialization_substitution(&source, self.method_impl_targets.get(&source.fn_name))
            else {
                continue;
            };
            if source
                    .type_args
                    .iter()
                    .any(|ty| type_mentions_params(ty, &source_params))
                    && !concrete_specializations
                        .contains(&self.ownership_callable_id(&source.fn_name, &source.type_args))
            {
                continue;
            }
            if !self.validate_specialization_identity(
                &source.fn_name,
                &source.type_args,
                source_span,
            ) {
                continue;
            }
            let targets = self
                .call_dependencies
                .get(&source.fn_name)
                .cloned()
                .unwrap_or_default();

            // Resolved source sites retain substitution structure even when
            // a symbolic target collides with another lossy mangled name.
            // Keep the reachability-only fallback for injected cleanup calls.
            let sites = self
                .ownership_call_sites
                .get(&source.fn_name)
                .cloned()
                .unwrap_or_default();
            let mut explicit_targets = HashSet::new();
            let mut specialized_targets = Vec::new();
            for site in sites.values() {
                checkpoint()?;
                let Some((callee, arguments)) = &site.target else {
                    continue;
                };
                if arguments.is_empty() {
                    self.add_dependency_edge(DependencyKind::Call, &source.mangled_name, callee);
                    continue;
                }
                explicit_targets.insert(typecheck::mangle_monomorphized(callee, arguments));
                specialized_targets.push((
                    callee.clone(),
                    arguments
                        .iter()
                        .map(|ty| substitute_type_kind(ty, &substitution))
                        .collect::<Vec<_>>(),
                ));
            }

            for target_name in targets {
                checkpoint()?;
                if explicit_targets.contains(&target_name) {
                    continue;
                }
                let Some(template) = template_monos.get(&target_name) else {
                    // A specialized generic body can call ordinary functions
                    // too (for example, Array.push[T] calls the non-generic
                    // array realloc intrinsic). Preserve those edges under
                    // the concrete caller so reachability indexes the callee.
                    self.add_dependency_edge(
                        DependencyKind::Call,
                        &source.mangled_name,
                        &target_name,
                    );
                    continue;
                };
                let type_args: Vec<TypeKind> = template
                    .type_args
                    .iter()
                    .map(|ty| substitute_type_kind(ty, &substitution))
                    .collect();
                specialized_targets.push((template.fn_name.clone(), type_args));
            }

            for variant in target_variants.get(&source.fn_name).into_iter().flatten() {
                specialized_targets.push((variant.clone(), source.type_args.clone()));
            }
            // Trait objects built from a type parameter use the concrete
            // type's vtable methods.
            let dyn_vtables = self
                .generic_dyn_vtables
                .get(&source.fn_name)
                .cloned()
                .unwrap_or_default();
            for (param, trait_name) in dyn_vtables {
                let Some(TypeKind::Named { name, type_args }) = substitution.get(&param) else {
                    continue;
                };
                let type_args: Vec<TypeKind> =
                    type_args.iter().map(|argument| argument.node.clone()).collect();
                for method in self.trait_method_slots.get(&trait_name).cloned().unwrap_or_default() {
                    let method_name = format!("{name}.{method}");
                    if type_args.is_empty() {
                        self.add_dependency_edge(
                            DependencyKind::Call,
                            &source.mangled_name,
                            &method_name,
                        );
                    } else {
                        specialized_targets.push((method_name, type_args.clone()));
                    }
                }
            }
            for (target_function, type_args) in specialized_targets {
                checkpoint()?;
                let target_params = self.generic_params_for_function(&target_function);
                let mangled_name = typecheck::mangle_monomorphized(&target_function, &type_args);
                let target = MonomorphizationInfo {
                    fn_name: target_function.clone(),
                    type_args: type_args.clone(),
                    mangled_name: mangled_name.clone(),
                };
                if type_args.iter().all(|ty| self.ownership_type_is_concrete(ty))
                    && let Some(impl_target) = self.uncovered_impl_target(&target)
                {
                    let method = target_function.rsplit('.').next().unwrap_or(&target_function);
                    let base = declare::type_kind_base_name(&impl_target);
                    let count = match &impl_target {
                        TypeKind::Named { type_args, .. } => type_args.len(),
                        _ => 0,
                    };
                    let shown: Vec<String> = type_args.iter().take(count).map(ToString::to_string).collect();
                    let message = format!(
                        "specialization `{}` calls `{method}` of `{base}[{}]`, but its impl is for `{impl_target}`",
                        source.mangled_name,
                        shown.join(", ")
                    );
                    let span = sites
                        .values()
                        .find(|site| {
                            site.target.as_ref().is_some_and(|(callee, _)| *callee == target_function)
                                || site.declaration.as_deref() == Some(target_function.as_str())
                        })
                        .map_or(source_span, |site| site.span);
                    if !self.errors.iter().any(|error| error.message == message) {
                        self.push_error(span, "S04", message);
                    }
                    continue;
                }
                if self
                    .bc_specialization_substitution(&target, self.method_impl_targets.get(&target_function))
                    .is_none()
                    || type_args
                        .iter()
                        .any(|ty| type_mentions_params(ty, &target_params))
                        && !type_args
                            .iter()
                            .all(|ty| self.ownership_type_is_concrete(ty))
                {
                    continue;
                }

                let target_span = self
                    .resolve_symbol(&target_function)
                    .map_or(source_span, |symbol| symbol.span);
                if !self.validate_specialization_identity(&target_function, &type_args, target_span)
                {
                    continue;
                }
                self.add_dependency_edge(DependencyKind::Call, &source.mangled_name, &mangled_name);
                // A dependency instantiated from a proven concrete caller
                // retains that provenance, even if a symbolic spelling was
                // registered first. Revisit it once when proof arrives late.
                let newly_concrete = concrete_specializations
                    .contains(&self.ownership_callable_id(&source.fn_name, &source.type_args))
                    && concrete_specializations
                        .insert(self.ownership_callable_id(&target_function, &type_args));
                if !known_mangled.insert(mangled_name.clone()) {
                    if newly_concrete {
                        pending.push(MonomorphizationInfo {
                            fn_name: target_function,
                            type_args,
                            mangled_name,
                        });
                    }
                    continue;
                }

                self.record_specialization_layout(&target_function, &target_params, &type_args);
                let specialization = MonomorphizationInfo {
                    fn_name: target_function,
                    type_args,
                    mangled_name,
                };
                pending.push(specialization.clone());
                self.monomorphizations.push(specialization);
            }
        }
        Ok(())
    }

    /// Register slots a field of a plain (non-`repr(C)`) struct occupies:
    /// a multi-slot value (a fixed array) is stored inline. Generic
    /// parameters keep one slot.
    pub(super) fn plain_field_slots(&self, ty: &TypeKind) -> usize {
        crate::runtime_layout::runtime_value_layout(&self.resolve_type_aliases(ty))
            .slot_count()
            .unwrap_or(1)
            .max(1)
    }

    pub(super) fn generic_params_for_function(&self, fn_name: &str) -> Vec<String> {
        let mut params = self
            .impl_generic_params
            .get(fn_name)
            .cloned()
            .unwrap_or_default();
        if let Some(symbol) = self.resolve_symbol(fn_name) {
            params.extend(symbol.generic_params.clone());
        }
        params
    }

    fn declared_type_parameters(&self, target: &str) -> Option<&Vec<String>> {
        let leaf = target.rsplit('.').next().unwrap_or(target);
        self.struct_generic_params
            .get(target)
            .or_else(|| self.struct_generic_params.get(leaf))
            .or_else(|| {
                self.scopes
                    .first()?
                    .get(target)
                    .or_else(|| self.scopes.first()?.get(leaf))
                    .filter(|symbol| symbol.kind == SymbolKind::TypeName)
                    .map(|symbol| &symbol.generic_params)
            })
    }

    fn impl_parameters_for_target(&self, target: &str, parameters: &[String]) -> Vec<String> {
        let declared = self.declared_type_parameters(target);
        parameters
            .iter()
            .filter(|name| {
                !name.contains('.')
                    && (declared.is_some_and(|params| params.contains(name))
                        || !self.is_declared_type_name(name))
            })
            .cloned()
            .collect()
    }

    fn resolved_impl_generic_parameters(&self, ty: &TypeKind) -> Vec<String> {
        let target = match ty {
            TypeKind::Named { name, .. } => name.as_str(),
            _ => return Vec::new(),
        };
        self.impl_parameters_for_target(target, &impl_generic_parameters(ty))
    }

    /// Fix the binders of every trait impl target by the declaration rule,
    /// once all forward declarations are known (as for impl methods above).
    fn resolve_trait_impl_binders(&mut self) {
        let mut targets = std::mem::take(&mut self.trait_impl_targets);
        for target in targets.values_mut().flatten() {
            target.binders = self.resolved_impl_generic_parameters(&target.ty);
        }
        self.trait_impl_targets = targets;
        let mut generic_impls = std::mem::take(&mut self.generic_trait_impls);
        for (_, target, _) in &mut generic_impls {
            target.binders = self.resolved_impl_generic_parameters(&target.ty);
        }
        self.generic_trait_impls = generic_impls;
    }

    fn record_specialization_layout(
        &mut self,
        fn_name: &str,
        generic_params: &[String],
        type_args: &[TypeKind],
    ) {
        let Some(symbol) = self.resolve_symbol(fn_name) else {
            return;
        };
        // A method takes its impl target's arguments, which a partly concrete
        // impl (`impl It[i64, B]`) does not bind one to one (plan C20gs).
        let specialization = MonomorphizationInfo {
            fn_name: fn_name.to_string(),
            type_args: type_args.to_vec(),
            mangled_name: String::new(),
        };
        let substitution: HashMap<String, TypeKind> = self
            .bc_specialization_substitution(&specialization, self.method_impl_targets.get(fn_name))
            .unwrap_or_else(|| generic_params.iter().cloned().zip(type_args.iter().cloned()).collect());
        let params = symbol
            .params
            .iter()
            .map(|param| substitute_type_kind(param, &substitution))
            .collect::<Vec<_>>();
        let result = symbol
            .ty
            .as_ref()
            .map(|ty| substitute_type_kind(ty, &substitution));
        self.record_fn_value_layout(
            fn_name,
            type_args,
            &params,
            result.as_ref(),
            symbol.variadic,
            symbol.span,
        );
    }

    fn build_symbol_table(&self) -> SymbolTable {
        let mut entries = Vec::new();

        if let Some(global_scope) = self.scopes.first() {
            for (name, symbol) in global_scope {
                entries.push(SymbolTableEntry {
                    scope_depth: 0,
                    name: name.clone(),
                    symbol: symbol.clone(),
                });
            }
        }

        for (idx, scope) in self.finished_scopes.iter().enumerate() {
            for (name, symbol) in scope {
                entries.push(SymbolTableEntry {
                    scope_depth: idx + 1,
                    name: name.clone(),
                    symbol: symbol.clone(),
                });
            }
        }

        entries.sort_by(|a, b| {
            a.scope_depth
                .cmp(&b.scope_depth)
                .then_with(|| a.name.cmp(&b.name))
        });

        SymbolTable { entries }
    }

    fn derive_callable_ownership_summaries(
        &self,
        symbol_table: &SymbolTable,
    ) -> Vec<CallableOwnershipSummary> {
        let mut summaries = symbol_table
            .entries
            .iter()
            .filter(|entry| entry.scope_depth == 0 && entry.symbol.kind == SymbolKind::Function)
            .filter_map(|entry| {
                let mut parameters = entry.symbol.generic_params.clone();
                if let Some(enclosing) = self.impl_generic_params.get(&entry.name) {
                    parameters.extend(enclosing.iter().cloned());
                }
                let resolved_params = entry
                    .symbol
                    .params
                    .iter()
                    .map(|ty| self.resolve_type_with_parameters(ty, &parameters, entry.symbol.span))
                    .collect::<Vec<_>>();
                let result = self.ownership_result_for_type(
                    entry
                        .symbol
                        .ty
                        .as_ref()
                        .map(|ty| {
                            self.resolve_type_with_parameters(ty, &parameters, entry.symbol.span)
                        })
                        .as_ref(),
                )?;
                let receiver_count = usize::from(
                    self.explicit_shared_receiver_methods.contains(&entry.name)
                        || self
                            .explicit_exclusive_receiver_methods
                            .contains(&entry.name)
                        || self.consuming_receiver_methods.contains(&entry.name),
                );
                let receiver = if receiver_count == 1 {
                    Some(self.ownership_capability_for_type(resolved_params.first()?)?)
                } else {
                    None
                };
                let fixed_count = resolved_params
                    .len()
                    .saturating_sub(usize::from(entry.symbol.variadic));
                let parameters = resolved_params[receiver_count..fixed_count]
                    .iter()
                    .map(|ty| self.ownership_capability_for_type(ty))
                    .collect::<Option<Vec<_>>>()?;
                let variadic = if entry.symbol.variadic {
                    let element = resolved_params.last()?;
                    Some(VariadicOwnership::Elements(
                        self.ownership_capability_for_type(element)?,
                    ))
                } else {
                    None
                };
                Some(CallableOwnershipSummary {
                    callable: entry.name.clone(),
                    receiver,
                    parameters,
                    variadic,
                    result,
                    has_body: self.source_function_symbols.contains(&entry.name),
                    generic_template: !self.generic_params_for_function(&entry.name).is_empty(),
                    // A source body, or (D-031) a QZI dependency body whose
                    // verified certificate is complete. Arguments its result
                    // may hold stay borrowed through the certificate's
                    // retained slots (`bc_result_retained_arguments`), and
                    // stores through arguments through its store pairs.
                    direct_call_eligible: ((self.source_function_symbols.contains(&entry.name)
                        || self
                            .certified_effects
                            .get(&entry.name)
                            .is_some_and(|record| record.is_complete()))
                        && !entry.symbol.unsafe_fn
                        && !entry.symbol.variadic
                        && !entry
                            .symbol
                            .attributes
                            .iter()
                            .any(|attribute| attribute == "intrinsic"))
                        || self.intrinsic_has_complete_effects(&entry.symbol),
                    source_effects_verified: false,
                    transitive_effects_verified: false,
                })
            })
            .collect::<Vec<_>>();
        summaries.sort_by(|left, right| left.callable.cmp(&right.callable));
        summaries
    }

    /// See `refresh_source_ownership_effects`: a safe prelude method of a
    /// `@contiguous_elements` type returning a plain scalar or nothing.
    fn is_trusted_container_mutator(&self, callable: &str) -> bool {
        let Some((owner, _)) = callable.rsplit_once('.') else {
            return false;
        };
        let Some(symbol) = self.resolve_symbol(callable) else {
            return false;
        };
        self.contiguous_element_contracts.contains_key(owner)
            && self.is_prelude_span(symbol.span)
            && !symbol.unsafe_fn
            && !symbol.variadic
            && (symbol.ty.as_ref().is_none_or(|ty| {
                let ty = self.resolve_type_aliases(ty);
                control_flow::is_plain_scalar(&ty) || matches!(ty, TypeKind::Void)
            }) || symbol.attributes.iter().any(|attribute| {
                // Codegen replaces these bodies; their result retention
                // ignores the placeholder body and keeps every reference
                // argument (`retention::overrides_body`), so `get_ref`'s
                // result still borrows the array (plan C20co). Not `remove`:
                // its owned result carries the array's views, which a
                // caller's derived store summary missed (`a.push(b.remove(0))`,
                // review of C20co).
                matches!(attribute.as_str(), "contiguous_element_borrow" | "contiguous_element_replace")
            }))
    }

    /// A compiler intrinsic that can neither store nor hand back a view:
    /// safe, not generic or variadic, taking only plain scalars and `str`
    /// views and returning a plain scalar or nothing (`__string_strlen`,
    /// `__string_byte_at`). Its effects are fully described, so callers
    /// such as `String.len` keep complete summaries (plan C20br: every
    /// function calling `b.len()` was opaque, and its callers assumed it
    /// stored `b`'s views into its exclusive arguments).
    fn intrinsic_has_complete_effects(&self, symbol: &Symbol) -> bool {
        let plain = |ty: &TypeKind| control_flow::is_plain_scalar(&self.resolve_type_aliases(ty));
        // Only the prelude's own declarations: a user `@intrinsic` naming
        // an intrinsic with another signature is not trusted.
        symbol.attributes.iter().any(|attribute| attribute == "intrinsic")
            && self.is_prelude_span(symbol.span)
            && !symbol.unsafe_fn
            && !symbol.variadic
            && symbol.generic_params.is_empty()
            && symbol.params.iter().all(|param| {
                plain(param) || matches!(self.resolve_type_aliases(param), TypeKind::Str)
            })
            && symbol.ty.as_ref().is_none_or(|ty| plain(ty) || matches!(self.resolve_type_aliases(ty), TypeKind::Void))
    }

    /// Refine source-call eligibility using the direct/opaque call facts
    /// gathered during type checking. The greatest fixed point intentionally
    /// accepts recursion when every edge remains within the safe-source set,
    /// and rejects any path that reaches an opaque boundary.
    fn refresh_source_ownership_effects(&mut self) {
        self.resolve_method_call_effects();
        self.resolve_typed_inert_calls();
        let mut summaries = self.derive_callable_ownership_summaries(&self.build_symbol_table());
        let candidates = summaries
            .iter()
            .filter(|summary| summary.direct_call_eligible)
            .map(|summary| summary.callable.clone())
            .collect::<BTreeSet<_>>();
        let mut verified = candidates.clone();
        // D-031: in a closed program a call through a `fn` value reaches only
        // the address-taken functions and closure literals of its shape; it
        // is as complete as all of them (plan C20bq: every function calling
        // a local closure was opaque, so its callers kept exclusive
        // arguments borrowed). The target scan reads the summaries' bodies.
        self.ownership_signature_index = summaries
            .iter()
            .map(|summary| (summary.callable.clone(), summary.clone()))
            .collect();
        self.closed_targets_cache.borrow_mut().clear();
        let indirect_targets: Vec<Option<Vec<String>>> = self
            .indirect_call_types
            .clone()
            .iter()
            .map(|ty| {
                self.closed_function_value_targets(ty).map(|targets| {
                    targets
                        .callees
                        .into_iter()
                        .chain(targets.closures.into_iter().map(|(creator, _, _)| creator))
                        .collect()
                })
            })
            .collect();
        let dynamic_targets: Vec<Option<Vec<String>>> = self
            .dynamic_call_sites
            .clone()
            .iter()
            .map(|(trait_name, method)| {
                self.closed_dynamic_targets(trait_name, method)
                    .filter(|targets| !targets.is_empty())
            })
            .collect();
        self.closed_targets_cache.borrow_mut().clear();

        // A prelude `@contiguous_elements` container's methods that hand
        // nothing back (`Array.push`, `Array.set`) reach the buffer through
        // pointer intrinsics, but their contract is the checker's own: they
        // store their arguments into `self`. Their summaries stay
        // conservative (they are generic templates), so a caller's store
        // through them is still assumed; only the caller no longer becomes
        // opaque (plan C20ck: every function pushing onto an `Array` was).
        let trusted: BTreeSet<String> = verified
            .iter()
            .filter(|callable| self.is_trusted_container_mutator(callable))
            .cloned()
            .collect();

        loop {
            let next = verified
                .iter()
                .filter(|callable| {
                    trusted.contains(*callable) || self.source_call_effects
                        .get(*callable)
                        .into_iter()
                        .flatten()
                        .enumerate()
                        .all(|(index, effect)| self.typed_inert_calls.contains(&((*callable).clone(), index)) || match effect {
                            OwnershipCallEffect::Direct(callee) => verified.contains(callee),
                            OwnershipCallEffect::Inert => true,
                            OwnershipCallEffect::Indirect(index) => indirect_targets
                                .get(*index)
                                .and_then(Option::as_ref)
                                .is_some_and(|targets| targets.iter().all(|target| verified.contains(target))),
                            OwnershipCallEffect::Dynamic(index) => dynamic_targets
                                .get(*index)
                                .and_then(Option::as_ref)
                                .is_some_and(|targets| targets.iter().all(|target| verified.contains(target))),
                            OwnershipCallEffect::Opaque | OwnershipCallEffect::Unavailable => false,
                        })
                })
                .cloned()
                .collect::<BTreeSet<_>>();
            if next == verified {
                break;
            }
            verified = next;
        }

        for summary in &mut summaries {
            summary.source_effects_verified = verified.contains(&summary.callable);
            summary.direct_call_eligible =
                summary.direct_call_eligible && summary.source_effects_verified;
        }
        self.ownership_signature_index = summaries
            .into_iter()
            .map(|summary| (summary.callable.clone(), summary))
            .collect();
        self.text_made_from = self.bc_collect_text_makers();
    }

    /// A method call: opaque until `resolve_method_call_effects` finds its
    /// statically resolved target.
    /// A literal without placeholders: no argument of this kind can carry
    /// anything of the caller's (plan C20f).
    pub(super) fn is_inert_argument(expr: &Expr) -> bool {
        match &expr.node {
            ExprKind::Group(inner) => Self::is_inert_argument(inner),
            ExprKind::Literal(Literal::String(text)) => !text.contains('{') && !text.contains('}'),
            ExprKind::Literal(_) => true,
            _ => false,
        }
    }

    /// A call of the Display-variadic function `callee` (D-024) that cannot
    /// reach the caller (plan C20f): each variadic value arrives as its
    /// display text, every fixed argument is a literal, a text or a number
    /// (`io.println(v)`, plan C20ni), and the result is a plain scalar or
    /// `void`, so the callee can keep no text and has no exclusive argument to
    /// store one into. `literal_prefix[i]` says whether positional argument
    /// `i` is a literal. Variadic bodies are
    /// never verified, so this rests on the signature and on safe code having
    /// no other escape for a text (no safe mutable statics; threads and `qo`
    /// are checked separately, D-036): a safe static or interior-mutable
    /// holder of `str` would require revisiting it.
    pub(super) fn is_inert_format_call(&self, callee: &str, literal_prefix: &[bool], has_named: bool) -> bool {
        let Some(symbol) = self.resolve_symbol(callee) else {
            return false;
        };
        let format_variadic = symbol.variadic
            && symbol.attributes.iter().any(|attribute| attribute == "str_variadic");
        let fixed = symbol.params.len().saturating_sub(1);
        format_variadic
            && !has_named
            && symbol.ty.as_ref().is_some_and(|ty| {
                let ty = self.resolve_type_aliases(ty);
                matches!(ty, TypeKind::Void | TypeKind::Bool) || Self::is_integer(&ty) || Self::is_float(&ty)
            })
            && literal_prefix.len() >= fixed
            && symbol.params.iter().zip(&literal_prefix[..fixed]).all(|(ty, literal)| {
                let ty = self.resolve_type_aliases(ty);
                *literal || matches!(ty, TypeKind::Str) || control_flow::is_plain_scalar(&ty)
            })
    }

    pub(super) fn is_literal_argument(expr: &Expr) -> bool {
        match &expr.node {
            ExprKind::Group(inner) => Self::is_literal_argument(inner),
            ExprKind::Literal(_) => true,
            _ => false,
        }
    }

    pub(super) fn record_method_call_effect(&mut self, span: Span) {
        let Some(caller) = self.current_function.last().cloned() else {
            return;
        };
        if self.source_function_symbols.contains(&caller) {
            let effects = self.source_call_effects.entry(caller.clone()).or_default();
            effects.push(OwnershipCallEffect::Opaque);
            self.method_call_effects.push((caller, effects.len() - 1, span));
        }
    }

    /// D-031: a method or module-path call whose target the type checker
    /// resolved statically (an inherent method, a module function) is a
    /// direct effect; dynamic dispatch keeps the call opaque. Whether the
    /// target's own effects are fully described is decided by the fixed point
    /// in `refresh_source_ownership_effects`.
    fn resolve_method_call_effects(&mut self) {
        // A span with several different targets (specializations of one
        // generic body) stays opaque.
        let mut targets: HashMap<(usize, usize), Option<String>> = HashMap::new();
        for annotation in &self.annotated_exprs {
            let Some(base) = annotation.declared_fn().map(str::to_string) else {
                continue;
            };
            targets
                .entry((annotation.span.start, annotation.span.end))
                .and_modify(|known| {
                    if known.as_ref() != Some(&base) {
                        *known = None;
                    }
                })
                .or_insert(Some(base));
        }
        for (caller, index, span) in std::mem::take(&mut self.method_call_effects) {
            if let Some(Some(target)) = targets.get(&(span.start, span.end)) {
                // An inert module function, or a method on a literal
                // receiver with inert arguments, cannot reach the caller.
                let receiver = self.explicit_shared_receiver_methods.contains(target)
                    || self.explicit_exclusive_receiver_methods.contains(target)
                    || self.consuming_receiver_methods.contains(target);
                let inert = match self.inert_method_calls.get(&(span.start, span.end)) {
                    Some(literal_receiver) => *literal_receiver || !receiver,
                    None => !receiver
                        && self
                            .format_method_calls
                            .get(&(span.start, span.end))
                            .is_some_and(|(literals, named)| self.is_inert_format_call(target, literals, *named)),
                };
                if let Some(effect) = self
                    .source_call_effects
                    .get_mut(&caller)
                    .and_then(|effects| effects.get_mut(index))
                {
                    *effect = if inert {
                        OwnershipCallEffect::Inert
                    } else {
                        OwnershipCallEffect::Direct(target.clone())
                    };
                }
            } else if let Some((trait_name, method)) = self
                .ownership_call_sites
                .get(&caller)
                .and_then(|sites| sites.get(&(span.start, span.end)))
                .and_then(|site| site.dynamic.as_ref())
                .cloned()
            {
                // Plan C20aa: a `dyn Trait` method call in a closed program
                // resolves to its closed implementations in
                // `refresh_source_ownership_effects`.
                self.dynamic_call_sites.push((trait_name, method));
                let dyn_index = self.dynamic_call_sites.len() - 1;
                if let Some(effect) = self
                    .source_call_effects
                    .get_mut(&caller)
                    .and_then(|effects| effects.get_mut(index))
                {
                    *effect = OwnershipCallEffect::Dynamic(dyn_index);
                }
            }
        }
    }

    /// Remember the effect just recorded for the call at `call` as a
    /// candidate for inert by the checked types of `args` (the receiver
    /// first for a method call; `resolve_typed_inert_calls`). Generic bodies
    /// are skipped: a type parameter may shadow a declared type there.
    pub(super) fn record_typed_inert_candidate(
        &mut self,
        call: Span,
        receiver: Option<Span>,
        args: Vec<Span>,
        path_target: Option<String>,
    ) {
        let Some(caller) = self.current_function.last().cloned() else {
            return;
        };
        if !self.source_function_symbols.contains(&caller)
            || self.current_generic_params.iter().any(|params| !params.is_empty())
        {
            return;
        }
        let Some(index) = self.source_call_effects.get(&caller).and_then(|effects| effects.len().checked_sub(1)) else {
            return;
        };
        self.typed_inert_candidates.push((caller, index, call, receiver, args, path_target));
    }

    /// A call cannot reach anything of its caller's (plan C20f) when every
    /// argument, the receiver included, is a `str`, a value whose checked
    /// type holds no reference, view, raw pointer, `fn` or `dyn`, or a
    /// reference (`&T`, `&T!`) to such a value (`b.len()` with `b: &String`,
    /// `v.push(n)` with `v: Array[usize]`), and the result is `void` or such
    /// a value (`Array.new()`). No argument can then hold a view, so the
    /// callee has nowhere to store one, and its result carries none. The
    /// result may be of any type when no operand is a reference or a view
    /// (`Array.new()` as an `Array[str]`). Like
    /// `is_inert_format_call`, this rests on safe code having no other
    /// escape (no safe mutable statics).
    fn resolve_typed_inert_calls(&mut self) {
        let candidates = std::mem::take(&mut self.typed_inert_candidates);
        for (caller, index, call, receiver, args, path_target) in candidates {
            // A value holding no view, a `str`, or a reference to such a
            // value: none of them can hold a view, so the callee has nothing
            // it could store into one and nowhere to store it.
            let value_free = |ty: &TypeKind| self.bc_holds_nothing_borrowed(ty);
            let borrow_free = |span: Span| {
                self.latest_annotation(span).and_then(|annotation| annotation.ty.as_ref()).is_some_and(|ty| {
                    match self.resolve_type_aliases(ty) {
                        TypeKind::Str => true,
                        TypeKind::Ref { inner } | TypeKind::MutRef { inner } => {
                            value_free(&self.resolve_type_aliases(&inner.node))
                        }
                        ty => value_free(&ty),
                    }
                })
            };
            let free_result = self.latest_annotation(call).and_then(|annotation| annotation.ty.as_ref()).is_some_and(|ty| {
                let ty = self.resolve_type_aliases(ty);
                matches!(ty, TypeKind::Void) || value_free(&ty)
            });
            // A value receiver is always an argument (also of a method whose
            // first parameter is not named `self`, review of C20f); only a
            // type or module path has none.
            let effect = self.source_call_effects.get(&caller).and_then(|effects| effects.get(index));
            // Only a resolved source function: a bodyless (`extern`) or
            // `unsafe` callee may keep a reference anywhere.
            let safe_function = |target: &str| {
                self.source_function_symbols.contains(target)
                    && self.resolve_symbol(target).is_some_and(|symbol| !symbol.unsafe_fn)
            };
            let safe_source = match effect {
                Some(OwnershipCallEffect::Direct(target)) => safe_function(target),
                Some(OwnershipCallEffect::Opaque) => {
                    receiver.is_none_or(|span| {
                        self.latest_annotation(span)
                            .and_then(|annotation| annotation.ty.as_ref())
                            .is_some_and(|ty| matches!(self.resolve_type_aliases(ty), TypeKind::Str))
                    }) && path_target.as_deref().is_some_and(safe_function)
                }
                _ => false,
            };
            if !safe_source {
                continue;
            }
            let operands = || receiver.into_iter().chain(args.iter().copied());
            // Operands that are no reference or view themselves give the
            // result nothing to borrow (`Array.new()` as an `Array[str]`).
            let owned = |span: Span| {
                self.latest_annotation(span)
                    .and_then(|annotation| annotation.ty.as_ref())
                    .is_some_and(|ty| value_free(&self.resolve_type_aliases(ty)))
            };
            if !(free_result && operands().all(borrow_free) || operands().all(owned)) {
                continue;
            }
            self.typed_inert_calls.insert((caller, index));
        }
    }

    /// A call through a `fn` value of type `ty` (a `CFn` stays opaque).
    pub(super) fn record_indirect_call_effect(&mut self, ty: &TypeKind) {
        // Inside a generic body a type parameter may shadow a declared type:
        // the site's shape is unknown there.
        let in_scope: Vec<String> = self.current_generic_params.iter().flatten().cloned().collect();
        if !matches!(ty, TypeKind::Fn { .. }) || self.mentions_type_parameter(ty, &in_scope) {
            self.record_source_call_effect(OwnershipCallEffect::Opaque);
            return;
        }
        self.indirect_call_types.push(ty.clone());
        let index = self.indirect_call_types.len() - 1;
        self.record_source_call_effect(OwnershipCallEffect::Indirect(index));
    }

    pub(super) fn record_source_call_effect(&mut self, effect: OwnershipCallEffect) {
        let Some(caller) = self.current_function.last() else {
            return;
        };
        if self.source_function_symbols.contains(caller) {
            self.source_call_effects
                .entry(caller.clone())
                .or_default()
                .push(effect);
        }
    }

    fn derive_callable_ownership_body_effects(
        &self,
        summaries: &[CallableOwnershipSummary],
    ) -> Vec<CallableOwnershipBodyEffects> {
        summaries
            .iter()
            .map(|summary| {
                let mut calls = if summary.has_body {
                    self.source_call_effects
                        .get(&summary.callable)
                        .cloned()
                        .unwrap_or_default()
                } else {
                    vec![OwnershipCallEffect::Unavailable]
                };
                calls.sort();
                calls.dedup();
                CallableOwnershipBodyEffects {
                    callable: summary.callable.clone(),
                    calls,
                }
            })
            .collect()
    }

    fn ownership_capability_for_type(&self, ty: &TypeKind) -> Option<OwnershipCapability> {
        match ty {
            TypeKind::Error | TypeKind::FlexibleArray { .. } => None,
            TypeKind::Ref { .. } => Some(OwnershipCapability::SharedBorrow),
            TypeKind::MutRef { .. } => Some(OwnershipCapability::ExclusiveBorrow),
            _ if self.bc_is_move_type(ty) => Some(OwnershipCapability::Move),
            _ => Some(OwnershipCapability::Copy),
        }
    }

    fn ownership_result_for_type(&self, ty: Option<&TypeKind>) -> Option<OwnershipResult> {
        match ty {
            Some(TypeKind::Void) | None => Some(OwnershipResult::NoValue),
            Some(TypeKind::Never) => Some(OwnershipResult::Never),
            Some(ty) => self
                .ownership_capability_for_type(ty)
                .map(OwnershipResult::Value),
        }
    }

    fn build_import_usage_map(
        &self,
        symbol_table: &SymbolTable,
        include_only_used: bool,
    ) -> HashMap<String, ImportInfo> {
        let mut map = HashMap::new();

        for entry in &symbol_table.entries {
            if !entry.symbol.is_import {
                continue;
            }

            if include_only_used && !entry.symbol.used {
                continue;
            }

            let full_path = entry
                .symbol
                .import_path
                .clone()
                .unwrap_or_else(|| entry.name.clone());

            map.insert(
                full_path.clone(),
                ImportInfo {
                    local_name: entry.name.clone(),
                    full_path,
                    used: entry.symbol.used,
                    span: entry.symbol.span,
                },
            );
        }

        map
    }

    fn build_dependency_graph(
        &self,
        checkpoint: &mut impl FnMut() -> Result<(), crate::cancel::Cancelled>,
    ) -> Result<DependencyGraph, crate::cancel::Cancelled> {
        let mut edges = Vec::with_capacity(self.dependency_edges.len());
        for (kind, from, to) in &self.dependency_edges {
            checkpoint()?;
            edges.push(DependencyEdge {
                from: from.clone(),
                to: to.clone(),
                kind: *kind,
            });
        }

        let mut calls_from = HashMap::with_capacity(self.call_dependencies.len());
        for (from, targets) in &self.call_dependencies {
            checkpoint()?;
            let mut target_names = Vec::with_capacity(targets.len());
            for target in targets {
                checkpoint()?;
                target_names.push(target.clone());
            }
            calls_from.insert(from.clone(), target_names);
        }

        Ok(DependencyGraph { edges, calls_from })
    }

    /// Insert a symbol into the current scope and report whether this call
    /// created the declaration. Callers that attach source metadata must only
    /// do so when this returns `true`.
    pub(super) fn declare(&mut self, name: String, symbol: Symbol) -> bool {
        let existing = self
            .scopes
            .last()
            .expect("semantic analyzer must always have at least one scope")
            .get(&name)
            .cloned();

        if let Some(prev) = existing {
            if symbol.is_import && prev.is_import {
                // Same-path duplicate import is a no-op (two modules both import std.io, etc.)
                if symbol.import_path == prev.import_path {
                    return false;
                }
                self.push_error(
                    symbol.span,
                    "S05",
                    format!(
                        "import name conflict for '{}' (previous import at {})",
                        name,
                        self.describe_span(prev.span)
                    ),
                );
                return false;
            }

            let prev_location = self.describe_span(prev.span);
            self.push_error(
                symbol.span,
                "S05",
                format!(
                    "duplicate declaration '{}' (previous declaration at {})",
                    name, prev_location
                ),
            );
            return false;
        }

        let current_scope = self
            .scopes
            .last_mut()
            .expect("semantic analyzer must always have at least one scope");
        current_scope.insert(name, symbol);
        true
    }

    /// Whether `name` refers to a declared type (struct, enum, trait, or
    /// alias-introduced type name) rather than a generic parameter of the
    /// function currently being checked.
    pub(super) fn is_declared_type_name(&self, name: &str) -> bool {
        if self
            .current_generic_params
            .iter()
            .flatten()
            .any(|param| param == name)
        {
            return false;
        }
        self.resolve_symbol(name)
            .is_some_and(|symbol| matches!(symbol.kind, SymbolKind::TypeName))
    }

    fn validate_declaration_aliases(
        &self,
        item: &Item,
        enclosing: &[String],
        checkpoint: &mut dyn FnMut() -> Result<(), crate::cancel::Cancelled>,
    ) -> Result<(), crate::cancel::Cancelled> {
        checkpoint()?;
        let check = |ty: &Type, parameters: &[String]| {
            self.resolve_type_with_parameters(&ty.node, parameters, ty.span);
        };
        match &item.node {
            ItemKind::TypeAlias {
                generic_params,
                aliased_type,
                attributes,
                ..
            } if item_should_include(attributes) => check(aliased_type, generic_params),
            ItemKind::Fn {
                generic_params,
                params,
                return_ty,
                attributes,
                ..
            } if item_should_include(attributes) => {
                let parameters = enclosing
                    .iter()
                    .chain(generic_params)
                    .cloned()
                    .collect::<Vec<_>>();
                for param in params {
                    check(&param.ty, &parameters);
                }
                check(return_ty, &parameters);
            }
            ItemKind::Struct {
                generic_params,
                fields,
                attributes,
                ..
            } if item_should_include(attributes) => {
                for field in fields {
                    check(&field.ty, generic_params);
                }
            }
            ItemKind::Enum {
                generic_params,
                variants,
                attributes,
                ..
            } if item_should_include(attributes) => {
                for variant in variants {
                    for ty in &variant.payload_types {
                        check(ty, generic_params);
                    }
                }
            }
            ItemKind::Trait {
                generic_params,
                methods,
                attributes,
                ..
            } if item_should_include(attributes) => {
                for method in methods {
                    let parameters = generic_params
                        .iter()
                        .chain(&method.generic_params)
                        .cloned()
                        .collect::<Vec<_>>();
                    for ty in &method.params {
                        check(ty, &parameters);
                    }
                    check(&method.return_ty, &parameters);
                }
            }
            ItemKind::ForeignGlobal { ty, attributes, .. } if item_should_include(attributes) => {
                check(ty, enclosing)
            }
            ItemKind::Impl {
                for_ty,
                trait_ty,
                methods,
            } => {
                let parameters = self.resolved_impl_generic_parameters(&for_ty.node);
                check(for_ty, &parameters);
                if let Some(ty) = trait_ty {
                    check(ty, &parameters);
                }
                for method in methods {
                    self.validate_declaration_aliases(method, &parameters, checkpoint)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Mark the `...values: Display` functions that format a template
    /// (`FORMAT_TEMPLATE`).
    fn mark_format_templates(&mut self) {
        let Some(scope) = self.scopes.first() else {
            return;
        };
        let formats = |name: &String, symbol: &Symbol| {
            let [.., template, _tail] = symbol.params.as_slice() else {
                return false;
            };
            // `fn_param_names` leaves a method's `self` out.
            let named = self.fn_param_names.get(name).map_or(symbol.params.len(), Vec::len);
            let ty = match self.resolve_type_aliases(template) {
                TypeKind::Ref { inner } => self.resolve_type_aliases(&inner.node),
                ty => ty,
            };
            named >= 2 && matches!(ty, TypeKind::Str)
        };
        let templates: Vec<String> = scope
            .iter()
            .filter(|(name, symbol)| {
                symbol.attributes.iter().any(|attribute| attribute == "str_variadic") && formats(name, symbol)
            })
            .map(|(name, _)| name.clone())
            .collect();
        for name in templates {
            if let Some(symbol) = self.scopes.first_mut().and_then(|scope| scope.get_mut(&name)) {
                symbol.attributes.push(crate::parser::format::FORMAT_TEMPLATE.to_string());
            }
        }
    }

    /// Checked transparent expansion. Failures are retained even when callers
    /// use the Error recovery type and only have shared access to the analyzer.
    pub(super) fn resolve_type_aliases(&self, ty: &TypeKind) -> TypeKind {
        self.resolve_type_with_parameters(ty, &[], Span::new(0, 0, 0, 0))
    }

    pub(super) fn resolve_type_with_parameters(
        &self,
        ty: &TypeKind,
        parameters: &[String],
        span: Span,
    ) -> TypeKind {
        let bound_names = self
            .current_generic_params
            .iter()
            .flatten()
            .chain(parameters)
            .cloned()
            .collect();
        match crate::type_resolution::resolve_type(
            ty,
            &self.type_aliases,
            &HashMap::new(),
            &bound_names,
            |name| {
                if span.start == 0 && span.end == 0 {
                    self.type_name_bindings
                        .get(name)
                        .map(|binding| binding.name.clone())
                } else {
                    self.source_type_contexts.canonical_name(name, span)
                }
            },
        ) {
            Ok(ty) => ty,
            Err(error) => {
                let span = error
                    .context_name()
                    .and_then(|name| self.scopes.first()?.get(name))
                    .map(|symbol| symbol.span)
                    .unwrap_or(span);
                self.alias_resolution_errors
                    .borrow_mut()
                    .entry(error.to_string())
                    .or_insert(span);
                TypeKind::Error
            }
        }
    }

    fn flush_alias_resolution_errors(&mut self) {
        for (message, span) in std::mem::take(self.alias_resolution_errors.get_mut()) {
            self.push_error(span, "S14", message);
        }
    }

    pub(super) fn resolve_symbol(&self, name: &str) -> Option<Symbol> {
        for scope in self.scopes.iter().rev() {
            if let Some(symbol) = scope.get(name) {
                return Some(symbol.clone());
            }
        }
        None
    }

    pub(super) fn resolve_for_read(&mut self, name: &str) -> Option<Symbol> {
        for scope in self.scopes.iter_mut().rev() {
            if let Some(symbol) = scope.get_mut(name) {
                symbol.used = true;
                if symbol.is_import
                    && let Some(path) = &symbol.import_path
                {
                    self.used_import_paths.insert(path.clone());
                }
                return Some(symbol.clone());
            }
        }
        None
    }

    pub(super) fn mark_initialized(&mut self, name: &str) {
        for scope in self.scopes.iter_mut().rev() {
            if let Some(symbol) = scope.get_mut(name) {
                symbol.initialized = true;
                return;
            }
        }
    }

    pub(super) fn set_symbol_const_value(&mut self, name: &str, value: Option<ConstValue>) {
        for scope in self.scopes.iter_mut().rev() {
            if let Some(symbol) = scope.get_mut(name) {
                symbol.const_value = value;
                return;
            }
        }
    }

    pub(super) fn enter_scope(&mut self) {
        self.scopes.push(HashMap::new());
    }

    pub(super) fn exit_scope_collect(&mut self) {
        let scope = self
            .scopes
            .pop()
            .expect("semantic analyzer must always have at least one scope");
        self.finished_scopes.push(scope.into_iter().collect());
    }

    pub(super) fn push_error(&mut self, span: Span, code: &'static str, message: String) {
        // Hidden D-044 capture references (`n'17`) read as `n`.
        let message = match crate::parser::captures::display_message(&message) {
            std::borrow::Cow::Borrowed(_) => message,
            std::borrow::Cow::Owned(shown) => shown,
        };
        self.errors.push(SemanticError {
            code,
            message,
            span,
        });
    }

    pub(super) fn push_warning(&mut self, span: Span, code: &'static str, message: String) {
        if self.is_library_span(span) {
            return;
        }
        self.warnings.push(SemanticWarning {
            code,
            message,
            span,
            suggestions: Vec::new(),
        });
    }

    pub(super) fn push_warning_with_suggestion(
        &mut self,
        span: Span,
        code: &'static str,
        message: String,
        suggestion: String,
    ) {
        if self.is_library_span(span) {
            return;
        }
        self.warnings.push(SemanticWarning {
            code,
            message,
            span,
            suggestions: vec![suggestion],
        });
    }

    pub(super) fn push_suggestion(&mut self, span: Option<Span>, message: String) {
        if let Some(s) = span
            && self.is_library_span(s)
        {
            return;
        }
        self.suggestions.push(SemanticSuggestion { message, span });
    }
}

impl Default for Analyzer {
    fn default() -> Self {
        Self::new()
    }
}

fn impl_generic_parameters(ty: &TypeKind) -> Vec<String> {
    match ty {
        TypeKind::Named { type_args, .. } => type_args
            .iter()
            .filter_map(|arg| match &arg.node {
                TypeKind::Named { name, type_args } if type_args.is_empty() => Some(name.clone()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn type_mentions_params(ty: &TypeKind, params: &[String]) -> bool {
    match ty {
        TypeKind::Named { name, type_args } => {
            (type_args.is_empty() && params.contains(name))
                || type_args
                    .iter()
                    .any(|argument| type_mentions_params(&argument.node, params))
        }
        TypeKind::Ref { inner }
        | TypeKind::MutRef { inner }
        | TypeKind::RawPtr { inner, .. }
        | TypeKind::FlexibleArray { elem_ty: inner }
        | TypeKind::Slice { elem_ty: inner } => type_mentions_params(&inner.node, params),
        TypeKind::Array { elem_ty, .. } => type_mentions_params(&elem_ty.node, params),
        TypeKind::Fn {
            params: arguments,
            return_ty,
        }
        | TypeKind::CFn {
            params: arguments,
            return_ty,
        } => {
            arguments
                .iter()
                .any(|argument| type_mentions_params(&argument.node, params))
                || type_mentions_params(&return_ty.node, params)
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use crate::lexer::Lexer;
    use crate::parser::{
        Parser,
        ast::{ItemKind, Span, Spanned, TypeKind},
    };

    use super::{
        Analyzer, ConstValue, ContiguousElementContract, DependencyKind, EnumInfo, MatchArmInfo,
        MatchArmKindInfo, MatchCandidate, OwnershipCallEffect, OwnershipCapability,
        OwnershipResult, SemanticReport, VariadicOwnership, strip_cfg_for,
    };

    fn parse_program(src: &str) -> crate::parser::ast::Program {
        let mut lexer = Lexer::new(src);
        let tokens = lexer.tokenize();
        let mut parser = Parser::new(tokens);
        parser.parse().expect("source must parse")
    }

    fn analyze(src: &str) -> SemanticReport {
        let program = parse_program(src);
        let mut analyzer = Analyzer::new();
        analyzer.analyze_program(&program)
    }

    #[test]
    fn builtin_len_is_not_a_method_of_every_struct() {
        // Plan C20bo: `Box[String].len()` reached code generation.
        let report = analyze(
            "struct B[T] { v: T, }\nstruct P { n: i32, }\nfn main() void { const b = B { v: 1 }; const p = P { n: 2 }; const x = b.len(); const y = p.len(); }\n",
        );
        let missing = report
            .errors
            .iter()
            .filter(|error| error.code == "S04" && error.message.contains("no method `len`"))
            .count();
        assert_eq!(missing, 2, "{:?}", report.errors);
        let builtin = analyze("fn main() void { const a: [i32; 2] = [1, 2]; const n = a.len(); const m = \"ab\".len(); }\n");
        assert!(builtin.errors.iter().all(|error| !error.message.contains("len")), "{:?}", builtin.errors);
    }

    #[test]
    fn explicit_format_arguments_are_checked_once() {
        let report = analyze(
            "pub fn show(template: str, ...args: Display) void {}\nfn main() void {\n    var z: i64;\n    show(\"z = {}\", z);\n}\n",
        );
        let uses = report
            .errors
            .iter()
            .filter(|error| error.code == "S02")
            .count();
        assert_eq!(uses, 1, "{:?}", report.errors);
    }

    #[test]
    fn placeholders_are_checked_for_use_after_move() {
        let report = analyze(
            "struct Job { id: i64, }\nfn take(job: Job) i64 { job.id }\nfn main() void {\n    const job = Job { id: 1 };\n    const n = take(job);\n    const line = \"id {job.id} {n}\";\n}\n",
        );
        assert!(
            report
                .errors
                .iter()
                .any(|error| error.message.contains("use of moved value 'job'")),
            "{:?}",
            report.errors
        );
    }

    #[test]
    fn never_returning_calls_end_a_function_path() {
        let report = analyze(
            "fn fail() ! { fail() }\nfn f(n: i32) i32 {\n    if (n > 0) { ret 1; }\n    fail();\n}\nfn main() void {}\n",
        );
        assert!(
            !report.errors.iter().any(|error| error.code == "S03"),
            "{:?}",
            report.errors
        );
    }

    #[test]
    fn multi_line_spans_underline_only_their_first_line() {
        let source = "fn f() i32 {\n    1\n}\n";
        let error = crate::semantic::types::SemanticError {
            code: "S03",
            message: "example".to_string(),
            span: Span::new(1, 1, 0, source.len()),
        };
        let rendered = error.render(source);
        let carets = rendered.matches('^').count();
        assert_eq!(carets, "fn f() i32 {".len(), "{rendered}");
    }

    #[test]
    fn only_qo_closures_consume_owned_captures() {
        let prelude = "struct Q[T] { v: T, }\nfn __qo_spawn[T](f: fn() T) Q[T] { Q { v: f() } }\nstruct Job { id: i64, }\nfn measure(text: Job) i64 { text.id }\n";
        let moved = analyze(&format!(
            "{prelude}fn main() void {{\n    const text = Job {{ id: 1 }};\n    const h = qo measure(text);\n}}\n"
        ));
        assert!(
            !moved.errors.iter().any(|error| error.message.contains("closure cannot capture")),
            "{:?}",
            moved.errors
        );
        let reused = analyze(&format!(
            "{prelude}fn main() void {{\n    const text = Job {{ id: 1 }};\n    const h = qo measure(text);\n    const again = measure(text);\n}}\n"
        ));
        assert!(
            reused.errors.iter().any(|error| error.message.contains("moved value 'text'")),
            "{:?}",
            reused.errors
        );
        let owned_result = analyze(&format!(
            "{prelude}fn make(id: i64) Job {{ Job {{ id: id }} }}\nfn main() void {{\n    const h = qo make(3 as i64);\n}}\n"
        ));
        assert!(
            !owned_result.errors.iter().any(|error| error.message.contains("closure return type")),
            "{:?}",
            owned_result.errors
        );
        let ordinary = analyze(&format!(
            "{prelude}fn main() void {{\n    const text = Job {{ id: 1 }};\n    const f: fn() i64 = || measure(text);\n}}\n"
        ));
        assert!(
            ordinary
                .errors
                .iter()
                .any(|error| error.message.contains("cannot move captured `text`")),
            "{:?}",
            ordinary.errors
        );
    }

    #[test]
    fn free_generic_calls_infer_arguments_or_require_explicit_ones() {
        let inferred = analyze(
            "fn id[T](x: T) T { x }\nfn apply[T](f: fn() T) T { f() }\nfn main() void {\n    const a: i64 = id(5 as i64);\n    const b: bool = apply(|| true);\n}\n",
        );
        assert!(inferred.errors.is_empty(), "{:?}", inferred.errors);
        // A binder that appears only in the result cannot be inferred.
        let result_only = analyze(
            "fn make[T]() T { make[T]() }\nfn main() void { const a: i64 = make(); }\n",
        );
        assert!(!result_only.errors.is_empty());
    }

    #[test]
    fn unused_loop_binders_point_at_their_names() {
        let source = "fn main() void {\n    for i : 0..3 {\n    }\n    for index, item : [1, 2] {\n    }\n}\n";
        let report = analyze(source);
        for (name, occurrence) in [("i", "i : 0"), ("index", "index,"), ("item", "item :")] {
            let warning = report
                .warnings
                .iter()
                .find(|warning| warning.code == "W01" && warning.message.contains(&format!("'{name}'")))
                .unwrap_or_else(|| panic!("missing W01 for {name}: {:?}", report.warnings));
            let start = source.find(occurrence).unwrap();
            assert_eq!(
                (warning.span.start, warning.span.end),
                (start, start + name.len()),
                "{name}"
            );
        }
    }

    #[test]
    fn try_requires_a_compatible_callable_return_wrapper() {
        for source in [
            "fn bad(value: Result[i32, i32]) i32 { ret value?; } fn main() void {}",
            "fn bad(value: Option[i32]) void { const item = value?; } fn main() void {}",
            "fn bad(value: Result[i32, i32]) Option[i32] { ret Some(value?); } fn main() void {}",
            "fn bad(value: Option[i32]) Result[i32, i32] { ret Ok(value?); } fn main() void {}",
            "fn bad(value: Result[i32, i32]) ! { const item = value?; } fn main() void {}",
            "fn bad(value: Option[i32, i32]) Option[i32] { ret Some(value?); } fn main() void {}",
            "fn bad(value: Result[i32]) Result[i32, i32] { ret Ok(value?); } fn main() void {}",
        ] {
            let report = analyze(source);
            assert!(
                report
                    .errors
                    .iter()
                    .any(|error| { error.code == "S14" && error.message.contains("`?`") }),
                "incompatible propagation accepted: {source}\n{:?}",
                report.errors
            );
        }
    }

    #[test]
    fn try_does_not_convert_error_payloads_or_unify_generic_binders() {
        for source in [
            "fn bad(value: Result[i32, i32]) Result[i32, f64] { ret Ok(value?); } fn main() void {}",
            "fn bad(value: Result[i32, i32]) Result[i32, u32] { ret Ok(value?); } fn main() void {}",
            "fn bad(value: Result[i32, *i32]) Result[i32, *u32] { ret Ok(value?); } fn main() void {}",
            "fn bad[E, F](value: Result[i32, E]) Result[i32, F] { ret Ok(value?); } fn main() void {}",
            "enum A { Failed, } enum B { Failed, } fn bad(value: Result[i32, A]) Result[i32, B] { ret Ok(value?); } fn main() void {}",
        ] {
            let report = analyze(source);
            assert!(
                report.errors.iter().any(|error| {
                    error.code == "S14"
                        && error.message.contains("`?`")
                        && error.message.contains("error type")
                }),
                "unchecked error conversion accepted: {source}\n{:?}",
                report.errors
            );
        }
    }

    #[test]
    fn try_uses_the_nearest_closure_return_context() {
        for declaration in [
            "var callback: fn() i32 = || failed()?;",
            "var callback = || failed()?;",
            "var callback: fn() i32 = || apply(|| failed()?);",
        ] {
            let source = format!(
                "fn failed() Result[i32, i32] {{ ret Err(7); }} fn apply(callback: fn() i32) i32 {{ ret callback(); }} fn outer() Result[i32, i32] {{ {declaration} ret Ok(1); }} fn main() void {{}}"
            );
            let report = analyze(&source);
            assert!(
                report
                    .errors
                    .iter()
                    .any(|error| { error.code == "S14" && error.message.contains("`?`") }),
                "closure inherited outer return wrapper: {source}\n{:?}",
                report.errors
            );
        }
    }

    #[test]
    fn try_preserves_aliases_generic_errors_and_different_success_types() {
        for source in [
            "fn map(value: Result[i32, i32]) Result[bool, i32] { ret Ok(value? > 0); } fn main() void {}",
            "fn map(value: Option[i32]) Option[bool] { ret Some(value? > 0); } fn main() void {}",
            "type ErrorCode = i32; type Input = Result[i32, ErrorCode]; type Output = Result[bool, i32]; fn map(value: Input) Output { ret Ok(value? > 0); } fn main() void {}",
            "type Maybe[T] = Option[T]; fn map(value: Maybe[i32]) Maybe[bool] { ret Some(value? > 0); } fn main() void {}",
            "fn map[E](value: Result[i32, E]) Result[bool, E] { ret Ok(value? > 0); } fn main() void {}",
            "type E = f64; fn map[E](value: Result[i32, E]) Result[bool, E] { ret Ok(value? > 0); } fn main() void {}",
            "struct Code[T] { value: T, } type Failure[E] = Code[E]; fn map[E](value: Result[i32, Failure[E]]) Result[bool, Code[E]] { ret Ok(value? > 0); } fn main() void {}",
            "struct Mapper {} impl Mapper { fn map(self: &Mapper, value: Result[i32, i32]) Result[bool, i32] { ret Ok(value? > 0); } } fn main() void {}",
            "fn outer(value: Option[i32]) Option[bool] { var callback: fn() i32 = || 1; ret Some(value? > callback()); } fn main() void {}",
            // The surrounding type gives the success type, the payload the error.
            "fn test() Result[i32, i32] { ret Ok(Result.Err(1)?); } fn main() void {}",
            "fn test() Result[i32, i32] { ret Ok(Err(1)?); } fn main() void {}",
        ] {
            let report = analyze(source);
            assert!(
                report.errors.is_empty(),
                "valid propagation rejected: {source}\n{:?}",
                report.errors
            );
        }
    }

    #[test]
    fn try_rejects_untyped_qualified_constructor_operands() {
        for operand in [
            "Option.Some(1)",
            "Option.None",
            "Result.Ok(1)",
            "Ok(1)",
        ] {
            let source =
                format!("fn test() Result[i32, i32] {{ ret Ok({operand}?); }} fn main() void {{}}");
            let report = analyze(&source);
            assert!(
                report
                    .errors
                    .iter()
                    .any(|error| { error.code == "S14" && error.message.contains("`?`") }),
                "untyped propagation operand accepted: {source}\n{:?}",
                report.errors
            );
        }
    }

    #[test]
    fn match_resolves_wrapper_aliases_and_preserves_borrowed_enum_gates() {
        for source in [
            "type Wrapped = Result[i32, i32]; fn test(value: Wrapped) i32 { ret match value { Ok(item): item, Err(code): code, }; } fn main() void {}",
            "type Maybe[T] = Option[T]; fn test(value: Maybe[bool]) bool { ret match value { Some(item): item, None: false, }; } fn main() void {}",
            "type Shared = &Option[i32]; fn test(value: Shared) bool { ret match value { Some(_): true, None: false, }; } fn main() void {}",
        ] {
            let report = analyze(source);
            assert!(
                report.errors.is_empty(),
                "alias match rejected: {source}\n{:?}",
                report.errors
            );
        }
        let report = analyze(
            "type Shared = &Option[String]; fn test(value: Shared) i32 { ret match value { Some(item): 1, None: 0, }; } fn main() void {}",
        );
        assert!(
            report
                .errors
                .iter()
                .any(|error| error.code == "S10" && error.message.contains("plain `Copy` value")),
            "borrowed alias exposed an owned payload: {:?}",
            report.errors
        );
    }

    #[test]
    fn try_return_context_is_restored_after_analysis() {
        let source = "fn probe() Option[i32] { ret Some(optional()?); } fn optional() Option[i32] { ret None; } fn main() void {}";
        let program = parse_program(source);
        let mut analyzer = Analyzer::new();
        let report = analyzer.analyze_program(&program);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert!(analyzer.current_return_type.is_none());
        let crate::parser::ast::ItemKind::Fn {
            body: Some(body), ..
        } = &program.items[0].node
        else {
            panic!("probe function");
        };
        let crate::parser::ast::StmtKind::Return(Some(value)) = &body.stmts[0].node else {
            panic!("probe return");
        };
        analyzer.type_check_expr(value, true);
        assert!(
            analyzer
                .errors
                .iter()
                .any(|error| { error.code == "S14" && error.message.contains("`?`") })
        );
        let report = analyzer.analyze_program(&parse_program("fn main() void {}"));
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert!(analyzer.current_return_type.is_none());
    }

    #[test]
    fn consuming_destructor_cannot_return_an_owner_or_scalar() {
        for result in ["Token", "i32"] {
            let source = format!(
                "struct Token {{ value: i32, }} impl Token {{ fn free(self: Token) {result}; }} fn main() void {{}}"
            );
            let report = analyze(&source);
            assert!(
                report.errors.iter().any(|error| {
                    error.code == "S14" && error.message.contains("destructor must return void")
                }),
                "{:?}",
                report.errors
            );
        }
        let report = analyze(
            "type Nothing = void; struct Token { value: i32, } impl Token { fn free(self: Token) Nothing; } fn main() void {}",
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        let report = analyze(
            "struct Token { value: i32, } impl Token { fn free(self: &Token) i32 { ret self.value; } } fn main() void {}",
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);
    }

    #[test]
    fn display_variadic_arguments_borrow_owned_strings_through_the_call() {
        let analyze_runtime = |source: &str| {
            let mut analyzer = Analyzer::new();
            analyzer.set_source_files(vec![super::SourceFile {
                path: "runtime.qz".into(),
                module_name: None,
                implicit_prelude: false,
                runtime_string: Some("String".into()),
                runtime_panic: None,
                type_imports: Vec::new(),
                start: 0,
                end: source.chars().count(),
                line_start: 1,
            }]);
            analyzer.analyze_program(&parse_program(source))
        };
        let declarations = "pub struct String { value: i32, data: str, } impl String { fn free(self: String) void {} fn len(self: &String) i32 { ret self.value; } } fn emit(template: str, ...args: Display) void {} fn consume(value: String) i32 { ret 0; }";
        let report = analyze_runtime(&format!(
            "{declarations} fn main() void {{ const value = String {{ value: 1, data: \"\" }}; emit(\"{{}}\", value); value.len(); }}"
        ));
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        let report = analyze_runtime(&format!(
            "{declarations} fn main() void {{ const value = String {{ value: 1, data: \"\" }}; emit(\"{{}}{{}}\", value, consume(value)); }}"
        ));
        assert!(
            report.errors.iter().any(|error| error.code == "S10"),
            "{:?}",
            report.errors
        );
        let report = analyze_module_pair_with_runtime(
            "pub fn apply(template: str, ...args: Display) void {}",
            "import helpers; pub struct String { value: i32, data: str, } impl String { fn free(self: String) void {} fn len(self: &String) i32 { ret self.value; } } fn main() void { const value = String { value: 1, data: \"\" }; helpers.apply(\"{}\", value); value.len(); }",
            Some("String"),
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert!(
            report
                .annotated_exprs
                .iter()
                .any(|annotation| annotation.resolved_fn.as_deref() == Some("helpers.apply"))
        );
    }

    #[test]
    fn shared_index_receiver_infers_concrete_element_and_keeps_owner_live() {
        let report = analyze(
            "trait Index[I, O] { fn index(self: &Self, i: I) O; } struct Buffer[T] { value: T, ptr: *u8, } @intrinsic(\"quazi.array.load\") unsafe fn load[T](base: *u8, index: usize) T; impl Index[usize, T] for Buffer[T] { fn index(self: &Buffer[T], i: usize) T { unsafe { ret load(self.ptr, i); } } } fn main() i32 { const items: Buffer[i32] = Buffer { value: 7, ptr: 0 }; const first: i32 = items[0]; const second: i32 = items[0]; ret first + second; }",
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert!(
            report
                .monomorphizations
                .iter()
                .any(|mono| mono.mangled_name == "Buffer.index<i32>")
        );
    }

    #[test]
    fn cancellable_analysis_stops_between_top_level_items() {
        let program = parse_program("fn first() void {}\nfn second() void {}\nfn main() void {}\n");
        let mut analyzer = Analyzer::new();
        let mut checkpoints_before_cancellation = 3;

        let result = analyzer.analyze_program_with_checkpoint(&program, || {
            if checkpoints_before_cancellation == 0 {
                Err(crate::cancel::Cancelled)
            } else {
                checkpoints_before_cancellation -= 1;
                Ok(())
            }
        });

        assert!(matches!(result, Err(crate::cancel::Cancelled)));
    }

    #[test]
    fn cancellable_analysis_stops_inside_a_single_function_body() {
        let program = parse_program(
            "fn main() void {\n\
             const first: i32 = 1;\n\
             const second: i32 = 2;\n\
             const third: i32 = 3;\n\
             const fourth: i32 = 4;\n\
             }\n",
        );
        let mut analyzer = Analyzer::new();
        let mut checkpoints_before_cancellation = 7;

        let result = analyzer.analyze_program_with_checkpoint(&program, || {
            if checkpoints_before_cancellation == 0 {
                Err(crate::cancel::Cancelled)
            } else {
                checkpoints_before_cancellation -= 1;
                Ok(())
            }
        });

        assert!(matches!(result, Err(crate::cancel::Cancelled)));
        assert!(
            analyzer.annotated_exprs.len() < 4,
            "cancellation must interrupt the function body before every statement is analyzed"
        );
    }

    #[test]
    fn cancellable_analysis_stops_before_a_c_style_for_initializer() {
        let program = parse_program("fn main() void { for var i = 0; ; {} }\n");
        let mut analyzer = Analyzer::new();
        let mut checkpoints_before_cancellation = 7;

        let result = analyzer.analyze_program_with_checkpoint(&program, || {
            if checkpoints_before_cancellation == 0 {
                Err(crate::cancel::Cancelled)
            } else {
                checkpoints_before_cancellation -= 1;
                Ok(())
            }
        });

        assert!(matches!(result, Err(crate::cancel::Cancelled)));
        assert!(analyzer.annotated_exprs.is_empty());
    }

    #[test]
    fn tree_shake_poll_stops_while_visiting_call_edges() {
        let program = parse_program("fn main() void {}\n");
        let mut analyzer = Analyzer::new();
        analyzer.add_dependency_edge(DependencyKind::Call, "main", "external");
        let mut checkpoints_before_cancellation = 2;

        let result = analyzer.run_tree_shake_pass(&program, &mut || {
            if checkpoints_before_cancellation == 0 {
                Err(crate::cancel::Cancelled)
            } else {
                checkpoints_before_cancellation -= 1;
                Ok(())
            }
        });

        // The first poll collects `main`, the second admits it to the BFS, and
        // the third is inside its outgoing-edge traversal.
        assert!(matches!(result, Err(crate::cancel::Cancelled)));
    }

    #[test]
    fn dependency_graph_poll_stops_before_copying_edges() {
        let mut analyzer = Analyzer::new();
        analyzer.add_dependency_edge(DependencyKind::Call, "main", "worker");

        let result = analyzer.build_dependency_graph(&mut || Err(crate::cancel::Cancelled));

        assert!(matches!(result, Err(crate::cancel::Cancelled)));
    }

    #[test]
    fn exhaustiveness_poll_stops_while_visiting_match_arms() {
        let span = Span::new(1, 1, 0, 1);
        let mut analyzer = Analyzer::new();
        analyzer.enums.insert(
            "Choice".to_string(),
            EnumInfo {
                variants: [("yes".to_string(), 0)].into_iter().collect(),
                variant_fields: [("yes".to_string(), Vec::new())].into_iter().collect(),
                order: vec!["yes".to_string()],
            },
        );
        analyzer.match_candidates.push(MatchCandidate {
            span,
            scrutinee_ty: Some(TypeKind::Named {
                name: "Choice".to_string(),
                type_args: Vec::new(),
            }),
            arms: vec![MatchArmInfo {
                span,
                kind: MatchArmKindInfo::Variant {
                    enum_name: None,
                    variant: "yes".to_string(),
                    payload: super::PayloadCoverage::Full,
                },
                has_guard: false,
            }],
        });
        let mut checkpoints_before_cancellation = 1;

        let result = analyzer.run_exhaustiveness_pass(&mut || {
            if checkpoints_before_cancellation == 0 {
                Err(crate::cancel::Cancelled)
            } else {
                checkpoints_before_cancellation -= 1;
                Ok(())
            }
        });

        // The first poll admits the candidate; the second is while walking its
        // match arms.
        assert!(matches!(result, Err(crate::cancel::Cancelled)));
    }

    #[test]
    fn guarded_match_arm_type_mismatch_span_includes_the_result_expression() {
        let source = r#"
enum Choice { First, Second, }
fn value(choice: Choice) i32 {
    ret match choice {
        First: 1,
        Second if true: "wrong",
    };
}
"#;
        let report = analyze(source);
        let mismatch = report
            .errors
            .iter()
            .find(|error| error.message.contains("match arm type mismatch"))
            .expect("guarded arm result type mismatch");
        let result_end = source.find("\"wrong\"").unwrap() + "\"wrong\"".len();

        assert_eq!(mismatch.span.end, result_end);
    }

    #[test]
    fn by_value_method_through_exclusive_reference_names_the_reference_kind() {
        let source = r#"
struct W { n: i32 }
impl W { fn take(self: W) i32 { self.n } }
fn main() i32 { var w: W = W { n: 1 }; ret (&w!).take(); }
"#;
        let report = analyze(source);
        let error = report
            .errors
            .iter()
            .find(|error| error.message.contains("takes `self` by value"))
            .expect("by-value receiver through a reference");
        assert!(!error.message.contains("shared reference"), "{}", error.message);
        assert!(error.message.contains("&Self!"), "{}", error.message);
    }

    #[test]
    fn unreachable_match_arm_span_includes_the_result_expression() {
        let source = r#"
enum Choice { First, Second, }
fn value(choice: Choice) i32 {
    ret match choice {
        First: 1,
        First: 2,
        Second: 3,
    };
}
"#;
        let report = analyze(source);
        let unreachable = report
            .warnings
            .iter()
            .find(|warning| warning.message.contains("already covered"))
            .expect("unreachable duplicate match arm warning");
        let result_end = source.find("First: 2").unwrap() + "First: 2".len();

        assert_eq!(unreachable.span.end, result_end);
    }

    #[test]
    fn accepts_unknown_aggregate_field_attributes_as_metadata() {
        let report = analyze(
            r#"
struct User {
    name: str @ini("username") @community_format(version=2),
}
fn main() void {}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "unexpected errors: {:?}",
            report.errors
        );
    }

    #[test]
    fn validates_contiguous_element_container_contracts() {
        let report = analyze(
            r#"
@contiguous_elements(element=T, pointer=storage, length=count)
struct Buffer[T] { storage: *u8, count: usize }
impl Buffer[T] { fn free(self: Buffer[T]) void {} }
fn main() void {}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "valid contiguous-element contract should analyze: {:?}",
            report.errors
        );
        assert_eq!(
            report.contiguous_element_contracts.get("Buffer"),
            Some(&ContiguousElementContract {
                element_param_index: 0,
                pointer_field: "storage".to_string(),
                length_field: "count".to_string(),
            })
        );

        let report = analyze(
            r#"
@contiguous_elements(element=U, pointer=storage, length=count)
struct Buffer[T] { storage: *u8, count: usize }
impl Buffer[T] { fn free(self: Buffer[T]) void {} }
fn main() void {}
"#,
        );
        assert!(report.errors.iter().any(|error| {
            error.code == "S14" && error.message.contains("not a generic parameter")
        }));

        let report = analyze(
            r#"
@contiguous_elements(element=T, pointer=count, length=storage)
struct Buffer[T] { storage: *u8, count: usize }
impl Buffer[T] { fn free(self: Buffer[T]) void {} }
fn main() void {}
"#,
        );
        assert!(report.errors.iter().any(|error| {
            error.code == "S14" && error.message.contains("pointer field `Buffer.count`")
        }));

        let report = analyze(
            r#"
@contiguous_elements(element=T, pointer=storage, length=count)
struct Buffer[T] { storage: *u8, count: usize }
impl Buffer[T] {
    fn free(self: Buffer[T]) void {}
    @contiguous_element_remove fn remove(self: &Buffer[T]!, index: usize) void {}
}
fn main() void {}
"#,
        );
        assert!(report.errors.iter().any(|error| {
            error.code == "S14" && error.message.contains("@contiguous_element_remove")
        }));
    }

    #[test]
    fn records_deterministic_callable_ownership_signatures() {
        let report = analyze(
            r#"
struct Token { value: i32 }
@repr(C) type Callback = fn(i32) i32;
impl Token { fn observe(self: &Token) void {} }
fn copy(value: i32, view: &Token, edit: &Token!) bool { ret true; }
fn plain_bytes(value: bytes, callback: Callback) bytes { ret value; }
fn move_array(value: [String; 2]) void {}
fn plain_array(value: [i32; 2]) void {}
fn transfer(value: Token) Token { ret value; }
fn generic[T](value: T) T { ret value; }
fn format_like(...parts: Display) void {}
@api("foreign") fn opaque(pointer: *Token) void;
"#,
        );
        assert!(
            report.errors.is_empty(),
            "semantic errors: {:?}",
            report.errors
        );
        let copy = report
            .callable_ownership_summaries
            .iter()
            .find(|summary| summary.callable == "copy")
            .unwrap();
        assert_eq!(
            copy.parameters,
            vec![
                OwnershipCapability::Copy,
                OwnershipCapability::SharedBorrow,
                OwnershipCapability::ExclusiveBorrow,
            ]
        );
        assert_eq!(
            copy.result,
            OwnershipResult::Value(OwnershipCapability::Copy)
        );
        assert!(copy.has_body);
        assert!(copy.direct_call_eligible);
        assert!(copy.source_effects_verified);
        assert_eq!(copy.receiver, None);
        assert_eq!(copy.variadic, None);
        assert!(!copy.transitive_effects_verified);

        let plain_bytes = report
            .callable_ownership_summaries
            .iter()
            .find(|summary| summary.callable == "plain_bytes")
            .unwrap();
        assert_eq!(
            plain_bytes.parameters,
            vec![OwnershipCapability::Copy, OwnershipCapability::Copy]
        );
        assert_eq!(
            plain_bytes.result,
            OwnershipResult::Value(OwnershipCapability::Copy)
        );

        let move_array = report
            .callable_ownership_summaries
            .iter()
            .find(|summary| summary.callable == "move_array")
            .unwrap();
        assert_eq!(move_array.parameters, vec![OwnershipCapability::Move]);
        // D-045: a fixed array of plain words is `Copy`.
        let plain_array = report
            .callable_ownership_summaries
            .iter()
            .find(|summary| summary.callable == "plain_array")
            .unwrap();
        assert_eq!(plain_array.parameters, vec![OwnershipCapability::Copy]);

        let transfer = report
            .callable_ownership_summaries
            .iter()
            .find(|summary| summary.callable == "transfer")
            .unwrap();
        assert_eq!(transfer.parameters, vec![OwnershipCapability::Move]);
        assert_eq!(
            transfer.result,
            OwnershipResult::Value(OwnershipCapability::Move)
        );

        let generic = report
            .callable_ownership_summaries
            .iter()
            .find(|summary| summary.callable == "generic")
            .unwrap();
        assert!(generic.generic_template);
        assert_eq!(generic.parameters, vec![OwnershipCapability::Copy]);

        let format_like = report
            .callable_ownership_summaries
            .iter()
            .find(|summary| summary.callable == "format_like")
            .unwrap();
        assert_eq!(
            format_like.variadic,
            Some(VariadicOwnership::Elements(OwnershipCapability::Copy))
        );

        let observe = report
            .callable_ownership_summaries
            .iter()
            .find(|summary| summary.callable == "Token.observe")
            .unwrap();
        assert_eq!(observe.receiver, Some(OwnershipCapability::SharedBorrow));
        assert!(observe.parameters.is_empty());

        let opaque = report
            .callable_ownership_summaries
            .iter()
            .find(|summary| summary.callable == "opaque")
            .unwrap();
        assert!(!opaque.has_body);
        assert!(!opaque.direct_call_eligible);
        assert!(!opaque.source_effects_verified);
        assert!(!opaque.transitive_effects_verified);
        let names = report
            .callable_ownership_summaries
            .iter()
            .map(|summary| summary.callable.as_str())
            .collect::<Vec<_>>();
        let mut sorted_names = names.clone();
        sorted_names.sort_unstable();
        assert_eq!(names, sorted_names, "summaries must have stable ordering");
        assert!(
            names
                .windows(3)
                .any(|window| window == ["copy", "format_like", "generic"])
        );
    }

    #[test]
    fn source_call_ownership_effects_require_a_closed_safe_call_graph() {
        let report = analyze(
            r#"
struct Token { value: i32 }
fn leaf(view: &Token) void {}
fn chain(view: &Token) void { leaf(view); }
fn opaque(view: &Token) void;
fn blocked(view: &Token) void { opaque(view); }
fn indirect(callback: fn(&Token) void, view: &Token) void { callback(view); }
fn cycle_left(view: &Token) void { cycle_right(view); }
fn cycle_right(view: &Token) void { cycle_left(view); }
fn main() void {}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "semantic errors: {:?}",
            report.errors
        );
        let summary = |name: &str| {
            report
                .callable_ownership_summaries
                .iter()
                .find(|summary| summary.callable == name)
                .unwrap()
        };

        for name in ["leaf", "chain", "cycle_left", "cycle_right"] {
            let callable = summary(name);
            assert!(callable.source_effects_verified, "{name}: {callable:?}");
            assert!(callable.direct_call_eligible, "{name}: {callable:?}");
            assert!(
                !callable.transitive_effects_verified,
                "source proof must not claim QZI verification: {name}: {callable:?}"
            );
        }
        let blocked = summary("blocked");
        assert!(!blocked.source_effects_verified, "{blocked:?}");
        assert!(!blocked.direct_call_eligible, "{blocked:?}");
        let indirect = summary("indirect");
        assert!(!indirect.source_effects_verified, "{indirect:?}");
        assert!(!indirect.direct_call_eligible, "{indirect:?}");

        let effects = |name: &str| {
            report
                .callable_ownership_body_effects
                .iter()
                .find(|effects| effects.callable == name)
                .unwrap()
        };
        assert_eq!(
            effects("chain").calls,
            vec![OwnershipCallEffect::Direct("leaf".to_string())]
        );
        assert_eq!(
            effects("blocked").calls,
            vec![OwnershipCallEffect::Direct("opaque".to_string())]
        );
        // A `fn`-value call; the program declares a bodyless function, so
        // its targets are not closed and the call stays unverified.
        assert_eq!(effects("indirect").calls, vec![OwnershipCallEffect::Indirect(0)]);
        assert_eq!(
            effects("opaque").calls,
            vec![OwnershipCallEffect::Unavailable]
        );

        let invalid = analyze("fn invalid() void { missing(); } fn main() void {}");
        assert!(invalid.errors.iter().any(|error| error.code == "S04"));
        let invalid_summary = invalid
            .callable_ownership_summaries
            .iter()
            .find(|summary| summary.callable == "invalid")
            .unwrap();
        assert!(
            !invalid_summary.source_effects_verified,
            "{invalid_summary:?}"
        );
        assert!(!invalid_summary.direct_call_eligible, "{invalid_summary:?}");
        assert_eq!(
            invalid
                .callable_ownership_body_effects
                .iter()
                .find(|effects| effects.callable == "invalid")
                .unwrap()
                .calls,
            vec![OwnershipCallEffect::Opaque]
        );
    }

    #[test]
    fn closed_function_value_calls_keep_source_effects_verified() {
        // Plan C20bq: a local closure called in `outer` left it opaque.
        let report = analyze(
            r#"
struct Token { value: i32 }
fn outer(t: &Token!) i32 { const g: fn(i32) i32 = |x| x + 1; t.value = g(t.value); ret t.value; }
fn main() void { var t = Token { value: 1 }; const n = outer(&t!) + t.value; }
"#,
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        let outer = report
            .callable_ownership_summaries
            .iter()
            .find(|summary| summary.callable == "outer")
            .unwrap();
        assert!(outer.source_effects_verified && outer.direct_call_eligible, "{outer:?}");
    }

    #[test]
    fn closed_dynamic_calls_keep_source_effects_verified_and_reject_generic_impls() {
        // Plan C20aa: closed `dyn` targets keep callers eligible; generic
        // implementing structs fail closed.
        let closed = analyze(
            r#"
trait Src { fn next_view(self: &Self!) str; }
struct Holder { s: str }
struct Out { v: str }
impl Src for Holder { fn next_view(self: &Holder!) str { ret self.s; } }
fn copy_from_dyn(d: &dyn Src!, out: &Out!) void { out.v = d.next_view(); }
fn main() void {
    const h = Holder { s: "hi" };
    var d: dyn Src = h;
    var out = Out { v: "" };
    copy_from_dyn(&d!, &out!);
}
"#,
        );
        assert!(closed.errors.is_empty(), "{:?}", closed.errors);
        let copy = closed
            .callable_ownership_summaries
            .iter()
            .find(|summary| summary.callable == "copy_from_dyn")
            .unwrap();
        assert!(copy.source_effects_verified && copy.direct_call_eligible, "{copy:?}");

        let generic = analyze(
            r#"
trait Src { fn next_view(self: &Self!) str; }
struct Boxed[T] { val: T }
struct Out { v: str }
impl Src for Boxed[T] { fn next_view(self: &Boxed[T]!) str { ret "static"; } }
fn copy_from_dyn(d: &dyn Src!, out: &Out!) void { out.v = d.next_view(); }
fn main() void {}
"#,
        );
        assert!(generic.errors.is_empty(), "{:?}", generic.errors);
        let copy_generic = generic
            .callable_ownership_summaries
            .iter()
            .find(|summary| summary.callable == "copy_from_dyn")
            .unwrap();
        assert!(!copy_generic.source_effects_verified && !copy_generic.direct_call_eligible, "{copy_generic:?}");
    }

    #[test]
    fn direct_call_signatures_preserve_named_borrow_capabilities() {
        let report = analyze(
            r#"
struct Token { value: i32 }
fn inspect(view: &Token, edit: &Token!) void { edit.value = view.value; }
fn main() void {
    var inspected = Token { value: 1 };
    var edited = Token { value: 0 };
    inspect(&inspected, edit = &edited!);
    inspected.value = 2;
    edited.value = 3;
}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "named source-call borrow capabilities regressed: {:?}",
            report.errors
        );
    }

    #[test]
    fn implicit_contiguous_cleanup_records_specialized_release_dependencies() {
        let report = analyze(
            r#"
struct Token { value: i32 }
impl Token { fn free(self: Token) void {} }

fn release_for[T](count: usize) void {}

@contiguous_elements(element=T, pointer=storage, length=count)
struct Buffer[T] { storage: *u8, count: usize }
impl Buffer[T] {
    fn free(self: Buffer[T]) void { release_for[T](self.count); }
}

fn take(value: Buffer[Token]) void {}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "semantic errors: {:?}",
            report.errors
        );
        assert!(
            report.monomorphizations.iter().any(|mono| {
                mono.fn_name == "Buffer.free" && mono.mangled_name.contains("Token")
            })
        );
        assert!(
            report.monomorphizations.iter().any(|mono| {
                mono.fn_name == "release_for" && mono.mangled_name.contains("Token")
            })
        );
        assert!(report.dependency_graph.edges.iter().any(|edge| {
            edge.kind == DependencyKind::Call
                && edge.from == "take"
                && edge.to.contains("Buffer.free")
                && edge.to.contains("Token")
        }));
    }

    #[test]
    fn implicit_cleanup_keeps_same_named_concrete_binder_provenance() {
        let report = analyze(
            r#"
struct T { value: i32 }
impl T { fn free(self: T) void {} }

fn release_for[T](count: usize) void {}

@contiguous_elements(element=T, pointer=storage, length=count)
struct Buffer[T] { storage: *u8, count: usize }
impl Buffer[T] {
    fn free(self: Buffer[T]) void { release_for[T](self.count); }
}

fn take(value: Buffer[T]) void {}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "semantic errors: {:?}",
            report.errors
        );
        assert!(
            report
                .monomorphizations
                .iter()
                .any(|mono| { mono.fn_name == "Buffer.free" && mono.mangled_name.contains("T") })
        );
        assert!(
            report
                .monomorphizations
                .iter()
                .any(|mono| { mono.fn_name == "release_for" && mono.mangled_name.contains("T") })
        );
        assert!(report.dependency_graph.edges.iter().any(|edge| {
            edge.kind == DependencyKind::Call
                && edge.from == "take"
                && edge.to.contains("Buffer.free")
                && edge.to.contains("T")
        }));
    }

    #[test]
    fn nested_contiguous_cleanup_records_every_concrete_release() {
        let report = analyze(
            r#"
struct Token { value: i32 }
impl Token { fn free(self: Token) void {} }

@contiguous_elements(element=T, pointer=storage, length=count)
struct Buffer[T] { storage: *u8, count: usize }
impl Buffer[T] { fn free(self: Buffer[T]) void {} }

fn take(value: Buffer[Buffer[Token]]) void {}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "semantic errors: {:?}",
            report.errors
        );
        for expected in ["Buffer_Token_", "Token"] {
            assert!(
                report
                    .monomorphizations
                    .iter()
                    .any(|mono| mono.fn_name == "Buffer.free"
                        && mono.mangled_name.contains(expected)),
                "missing nested cleanup specialization `{expected}`: {:?}",
                report.monomorphizations
            );
            assert!(
                report.dependency_graph.edges.iter().any(|edge| {
                    edge.kind == DependencyKind::Call
                        && edge.from == "take"
                        && edge.to.contains(expected)
                }),
                "missing cleanup dependency for `{expected}`: {:?}",
                report.dependency_graph.edges
            );
        }
    }

    #[test]
    fn contiguous_cleanup_uses_the_declared_element_parameter_position() {
        let report = analyze(
            r#"
struct Token { value: i32 }
impl Token { fn free(self: Token) void {} }

@contiguous_elements(element=T, pointer=storage, length=count)
struct Buffer[Marker, T] { storage: *u8, count: usize }
impl Buffer[Marker, T] { fn free(self: Buffer[Marker, T]) void {} }

fn take(value: Buffer[i32, Buffer[i32, Token]]) void {}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "semantic errors: {:?}",
            report.errors
        );
        assert_eq!(
            report.contiguous_element_contracts.get("Buffer"),
            Some(&ContiguousElementContract {
                element_param_index: 1,
                pointer_field: "storage".to_string(),
                length_field: "count".to_string(),
            })
        );
        let releases = report
            .monomorphizations
            .iter()
            .filter(|mono| mono.fn_name == "Buffer.free")
            .map(|mono| mono.mangled_name.as_str())
            .collect::<Vec<_>>();
        assert!(
            releases.iter().any(|name| name.contains("Token")),
            "the nested element release must be retained: {releases:?}"
        );
        assert!(
            releases.len() >= 2,
            "outer and nested container releases must both be retained: {releases:?}"
        );
    }

    #[test]
    fn generic_contiguous_cleanup_specializes_for_reachable_calls() {
        let report = analyze(
            r#"
struct Token { value: i32 }
impl Token { fn free(self: Token) void {} }

@contiguous_elements(element=T, pointer=storage, length=count)
struct Buffer[T] { storage: *u8, count: usize }
impl Buffer[T] { fn free(self: Buffer[T]) void {} }

fn pass_through[T](value: Buffer[T]) void {}
fn call(value: Buffer[Token]) void { pass_through[Token](value); }
"#,
        );
        assert!(
            report.errors.is_empty(),
            "semantic errors: {:?}",
            report.errors
        );
        assert!(
            report
                .monomorphizations
                .iter()
                .any(|mono| mono.mangled_name == "Buffer.free<Token>"),
            "reachable generic cleanup must retain its concrete release: {:?}",
            report.monomorphizations
        );
    }

    #[test]
    fn records_ordered_serialization_derive_metadata() {
        let source = r#"
type UserName = str;
@derive(Deserialize)
struct User {
    name: UserName @json(name="display_name") @community_format(version=2),
    active: bool,
}
fn main() void {}
"#;
        let report = analyze(source);
        // A borrowed `str` field cannot own decoded text (В19В matrix).
        let error = report
            .errors
            .iter()
            .find(|error| {
                error.code == "S14"
                    && error
                        .message
                        .contains("Deserialize does not support field 'name' of type str")
            })
            .expect("a borrowed str field must be rejected by Deserialize");
        assert_eq!(error.span.start, source.find("UserName @json").unwrap());
        let metadata = report
            .serialization_derives
            .get("User")
            .expect("serialization derive metadata");
        assert_eq!(metadata.type_name, "User");
        assert_eq!(metadata.requested_traits, ["Deserialize"]);
        assert_eq!(metadata.fields.len(), 2);
        assert_eq!(metadata.fields[0].name, "name");
        assert_eq!(
            metadata.fields[0].json_name.as_deref(),
            Some("display_name")
        );
        assert!(matches!(metadata.fields[0].ty, TypeKind::Str));
        assert_eq!(metadata.fields[0].attributes[1].name, "community_format");
        assert_eq!(metadata.fields[1].name, "active");
        assert_eq!(metadata.fields[1].json_name, None);
    }

    #[test]
    fn derived_codec_fields_cover_the_wide_matrix() {
        let source = r#"
import std.codec;
type Count = u16;
type Maybe[T] = Option[T];
@derive(Serialize, Deserialize)
struct Inner { x: i32, }
@derive(Serialize, Deserialize)
struct Outer {
    count: Count,
    ratio: f32,
    inner: Inner,
    items: Array[Inner],
    maybe: Option[Count],
    later: Maybe[Inner],
}
struct Plain { x: i64, }
@derive(Serialize, Deserialize)
struct Rejected { grid: Array[Array[i64]], plain: Plain, }
fn main() void {}
"#;
        let mut analyzer = Analyzer::new();
        let report = analyzer.analyze_program(&super::expand_serialize_derives(&parse_program(source)));
        let messages: Vec<&str> = report.errors.iter().map(|error| error.message.as_str()).collect();
        assert!(
            !messages.iter().any(|message| message.contains("'count'")
                || message.contains("'ratio'")
                || message.contains("'inner'")
                || message.contains("'items'")
                || message.contains("'maybe'")
                || message.contains("'later'")),
            "{messages:?}"
        );
        for expected in [
            "Serialize does not support field 'grid'",
            "Deserialize does not support field 'grid'",
            "Serialize field 'plain' has type Plain, which does not implement Serialize",
            "Deserialize field 'plain' has type Plain, which does not define `from_json`",
        ] {
            assert!(
                messages.iter().any(|message| message.contains(expected)),
                "{expected}: {messages:?}"
            );
        }
    }

    #[test]
    fn serialize_and_deserialize_can_be_derived_together() {
        let source = r#"
@derive(Serialize, Deserialize)
struct Request { value: bool, }
fn main() void {}
"#;
        let report = analyze(source);
        assert!(
            !report.errors.iter().any(|error| error.message.contains("Deserialize")),
            "{:?}",
            report.errors
        );
        let metadata = report
            .serialization_derives
            .get("Request")
            .expect("derive metadata for the generated codec methods");
        assert_eq!(metadata.requested_traits, ["Serialize", "Deserialize"]);
    }

    #[test]
    fn serde_keys_prefer_the_format_then_every_format_then_the_name() {
        use crate::parser::ast::{AttrArg, AttrVal, Attribute};
        let attribute = |keys: &[&str]| Attribute {
            name: "serde".into(),
            args: keys
                .iter()
                .map(|key| AttrArg::Positional(AttrVal::Str((*key).into())))
                .collect(),
            span: Span::new(0, 0, 0, 0),
        };
        let keys = [
            attribute(&["*:wide", "toml:tall"]),
            attribute(&["json:narrow"]),
        ];
        assert_eq!(super::serde_key(&keys, "json", "both"), "narrow");
        assert_eq!(super::serde_key(&keys, "toml", "both"), "tall");
        assert_eq!(super::serde_key(&keys, "ini", "both"), "wide");
        assert_eq!(
            super::serde_key(&[attribute(&["short"])], "ini", "long"),
            "short"
        );
        assert_eq!(super::serde_key(&[], "json", "name"), "name");
    }

    #[test]
    fn serde_field_keys_apply_to_derived_json_codecs() {
        let source = r#"
    @derive(Serialize, Deserialize)
    struct Square {
        side: f64 @serde("json:alpha", "toml:alpha"),
        aaaa: f64 @serde("*:bbbbb"),
        plain: f64 @serde("toml:only"),
    }
    fn main() void {}
    "#;
        let report = analyze(source);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        let fields = &report.serialization_derives["Square"].fields;
        let keys: Vec<Option<&str>> = fields
            .iter()
            .map(|field| field.json_name.as_deref())
            .collect();
        assert_eq!(keys, [Some("alpha"), Some("bbbbb"), None]);
    }

    #[test]
    fn serde_duplicate_keys_are_reported_per_requested_format() {
        let duplicates = |source: &str| -> Vec<String> {
            analyze(source)
                .errors
                .into_iter()
                .map(|error| error.message)
                .filter(|message| message.contains("is used by both"))
                .collect()
        };
        assert!(
            duplicates(
                r#"@serde("ini") struct A { a: i32 @serde("json:k"), b: i32 @serde("json:k") }"#
            )
            .is_empty()
        );
        assert_eq!(
            duplicates(r#"@serde("ini") struct A { a: i32 @serde("k"), b: i32 @serde("k") }"#),
            ["INI key 'k' is used by both 'a' and 'b'"]
        );
        assert_eq!(
            duplicates(r#"@derive(Serialize) struct A { a: i32 @serde("*:b"), b: i32 }"#),
            ["JSON key 'b' is used by both 'a' and 'b'"]
        );
    }

    #[test]
    fn serde_keys_reject_miscased_formats_and_ini_syntax() {
        let messages = |source: &str| -> Vec<String> {
            analyze(source)
                .errors
                .into_iter()
                .map(|error| error.message)
                .collect()
        };
        assert!(
            messages(r#"@derive(Serialize) struct A { a: i32 @serde("JSON:k") }"#)
                .iter()
                .any(|message| message == "@serde format `JSON` is spelled `json`")
        );
        // Unknown lowercase formats stay open for formats built later.
        assert!(
            messages(r#"@derive(Serialize) struct A { a: i32 @serde("toml:k") }"#)
                .iter()
                .all(|message| !message.contains("@serde"))
        );
        for key in ["ini:a=b", "ini:[x]", "*: spaced"] {
            let source = format!(r#"@serde("ini") struct A {{ a: i32 @serde("{key}") }}"#);
            assert!(
                messages(&source)
                    .iter()
                    .any(|message| message.starts_with("INI key")),
                "{key}"
            );
        }
    }

    #[test]
    fn generated_serialize_conflict_points_at_the_derive_attribute() {
        let source = r#"
@derive(Serialize)
struct Request { value: bool, }

impl Serialize for Request {
    pub fn to_json(self: Request) Result[String, EncodeError] {
        ret Ok(String.from("manual"));
    }
}
fn main() void {}
"#;
        let program = strip_cfg_for(&parse_program(source), "linux", "x86_64", "sysv");
        let mut analyzer = Analyzer::new();
        let report = analyzer.analyze_program(&program);
        let error = report
            .errors
            .iter()
            .find(|error| {
                error
                    .message
                    .contains("duplicate declaration 'Request.to_json'")
            })
            .expect("derive and explicit Serialize impl must conflict");
        assert_eq!(error.span.start, source.find("@derive").unwrap());
    }

    #[test]
    fn panic_handler_requires_the_runtime_panicinfo_abi_and_never_return() {
        let report = analyze(
            r#"
struct PanicInfo { message: str, file: str, line: usize, }
struct Lookalike { message: str, file: str, line: usize, }

@panic_handler
fn valid(info: PanicInfo) ! { panic("stop"); }

@panic_handler
fn text(info: str) ! { panic(info); }

@panic_handler
fn lookalike(info: Lookalike) ! { panic("stop"); }

@panic_handler
fn returning(info: PanicInfo) void { ret; }

@panic_handler
fn variadic(info: PanicInfo, ...extra: str) ! { panic("stop"); }

@panic_handler
fn generic[T](info: PanicInfo) ! { panic("stop"); }

@panic_handler
fn duplicate(info: PanicInfo) ! { panic("stop"); }

fn main() void {}
"#,
        );
        assert!(
            report
                .errors
                .iter()
                .any(|error| error.message.contains("text' parameter must be PanicInfo")),
            "str handler must be rejected: {:?}",
            report.errors
        );
        assert!(
            report.errors.iter().any(|error| {
                error
                    .message
                    .contains("lookalike' parameter must be PanicInfo")
            }),
            "unrelated named handler parameter must be rejected: {:?}",
            report.errors
        );
        assert!(
            report
                .errors
                .iter()
                .any(|error| error.message.contains("returning' must return !")),
            "returning handler must be rejected: {:?}",
            report.errors
        );
        assert!(
            report.errors.iter().any(|error| {
                error
                    .message
                    .contains("variadic' must take exactly one PanicInfo parameter")
            }),
            "variadic handler must be rejected: {:?}",
            report.errors
        );
        assert!(
            report
                .errors
                .iter()
                .any(|error| error.message.contains("generic' cannot be generic")),
            "generic handler must be rejected: {:?}",
            report.errors
        );
        assert!(
            report
                .errors
                .iter()
                .any(|error| error.message.contains("only one @panic_handler is allowed")),
            "multiple handlers must be rejected: {:?}",
            report.errors
        );
    }

    #[test]
    fn generic_structs_derive_serialize_with_bounded_parameters() {
        // C11 stage 1: bounded parameters serialize; Deserialize of a generic
        // struct is rejected with one precise error.
        let report = analyze(
            r#"
@derive(Serialize)
struct Pair[T: Serialize] { name: String, value: T, all: Array[T], maybe: Option[T], }
@derive(Serialize, Deserialize)
struct Both[T: Serialize] { value: T, }
fn main() void {}
"#,
        );
        let messages: Vec<&str> = report.errors.iter().map(|error| error.message.as_str()).collect();
        // The unit analyzer has no std prelude, so the bounds themselves
        // are reported as unknown traits; only the derive checks matter here.
        let derive_errors: Vec<&&str> = messages
            .iter()
            .filter(|message| !message.contains("does not name a trait"))
            .collect();
        assert_eq!(
            derive_errors,
            [&"Deserialize is not available for generic structs yet; derive Serialize only, or decode a concrete struct"],
            "{messages:?}"
        );
        assert!(
            messages
                .iter()
                .any(|message| message.contains("Deserialize is not available for generic structs yet")),
            "{messages:?}"
        );
    }

    #[test]
    fn rejects_invalid_or_misplaced_json_field_attributes() {
        let report = analyze(
            r#"
struct Plain {
    value: str @json(name="value"),
}
@derive(Serialize, Serialize)
struct Invalid {
    first: str @json(name="first") @json(alias="first"),
    second: str @json(name=""),
    third: str @json(name="first"),
}
@derive(Serialize)
struct Generic[T] { value: T, }
@derive(Deserialize)
union Value { integer: i32, }
fn main() void {}
"#,
        );
        let messages: Vec<&str> = report
            .errors
            .iter()
            .map(|error| error.message.as_str())
            .collect();
        assert!(
            messages
                .iter()
                .any(|message| message.contains("only valid"))
        );
        assert!(
            messages
                .iter()
                .any(|message| message.contains("must be exactly"))
        );
        assert!(
            messages
                .iter()
                .any(|message| message.contains("JSON key 'first'"))
        );
        assert!(
            messages
                .iter()
                .any(|message| message.contains("duplicate serialization derive"))
        );
        assert!(
            messages
                .iter()
                .any(|message| message.contains("has the type parameter T; bound it: `Generic[T: Serialize]`"))
        );
        assert!(
            messages
                .iter()
                .any(|message| message.contains("not unions"))
        );
    }

    fn analyze_module_pair(module_src: &str, main_src: &str) -> SemanticReport {
        analyze_module_pair_with_runtime(module_src, main_src, None)
    }

    fn analyze_module_pair_with_runtime(
        module_src: &str,
        main_src: &str,
        runtime: Option<&str>,
    ) -> SemanticReport {
        let merged = format!("{module_src}\n{main_src}");
        let module_len = module_src.chars().count();
        let type_imports: Vec<_> = parse_program(module_src)
            .items
            .iter()
            .filter_map(|item| {
                let name = match &item.node {
                    ItemKind::Struct {
                        name, public: true, ..
                    }
                    | ItemKind::Enum {
                        name, public: true, ..
                    }
                    | ItemKind::Trait {
                        name, public: true, ..
                    }
                    | ItemKind::TypeAlias {
                        name, public: true, ..
                    } => name,
                    _ => return None,
                };
                Some(super::SourceTypeImport {
                    selector_span: Span::new(1, 1, module_len + 1, module_len + 1),
                    source_name: format!("helpers.{name}"),
                    target_path: "helpers.qz".into(),
                    target_name: name.clone(),
                })
            })
            .collect();
        let source_files = vec![
            super::SourceFile {
                path: "helpers.qz".to_string(),
                module_name: Some("helpers".to_string()),
                implicit_prelude: false,
                runtime_string: None,
                runtime_panic: None,
                type_imports: Vec::new(),
                start: 0,
                end: module_len,
                line_start: 1,
            },
            super::SourceFile {
                path: "main.qz".to_string(),
                module_name: None,
                implicit_prelude: false,
                runtime_string: runtime.map(str::to_owned),
                runtime_panic: None,
                type_imports,
                start: module_len + 1,
                end: merged.chars().count(),
                line_start: module_src.lines().count() + 1,
            },
        ];
        let mut lexer = Lexer::new(&merged);
        let mut parser =
            Parser::new_with_source_files(lexer.tokenize(), &merged, source_files.clone());
        let program = parser.parse().expect("module pair must parse");
        let mut analyzer = Analyzer::new();
        analyzer.set_source_files(source_files);
        analyzer.set_namespaced_paths(std::collections::HashSet::from(["helpers.qz".to_string()]));
        analyzer.set_library_fns(std::collections::HashSet::from([
            "helpers.apply".to_string()
        ]));
        analyzer.analyze_program(&program)
    }

    #[test]
    fn strips_cfg_for_an_explicit_target() {
        let program = parse_program(
            r#"
@cfg(target_os="linux") type platform_word = i64;
@cfg(target_os="windows") type platform_word = i32;
@cfg(target_abi="sysv") fn linux_only() void {}
@cfg(target_abi="win64") fn windows_only() void {}
@cfg(target_os="windows") import pkg.only_windows;
"#,
        );
        let linux = strip_cfg_for(&program, "linux", "x86_64", "sysv");
        let names: Vec<_> = linux
            .items
            .iter()
            .map(|item| match &item.node {
                ItemKind::TypeAlias { name, .. } | ItemKind::Fn { name, .. } => name.as_str(),
                _ => "",
            })
            .collect();
        assert_eq!(names, ["platform_word", "linux_only"]);
        assert!(
            linux
                .items
                .iter()
                .all(|item| !matches!(item.node, ItemKind::Import(_)))
        );
        assert!(linux.items.iter().all(|item| match &item.node {
            ItemKind::TypeAlias { attributes, .. } | ItemKind::Fn { attributes, .. } =>
                attributes.iter().all(|attribute| attribute.name != "cfg"),
            _ => true,
        }));
    }

    #[test]
    fn reports_type_mismatch_in_const() {
        let report = analyze(
            r#"
fn main() void {
    const x: i32 = "";
}
"#,
        );
        assert!(
            report
                .errors
                .iter()
                .any(|e| e.message.contains("type mismatch"))
        );
    }

    #[test]
    fn rejects_nonsensical_string_and_struct_comparisons() {
        let string_report = analyze("fn bad(s: str) bool { ret s == 1; }");
        assert!(string_report.errors.iter().any(|error| error.code == "S01"));

        let ordering_report =
            analyze("struct Value { n: i32, } fn bad(a: Value, b: Value) bool { ret a < b; }");
        assert!(
            ordering_report
                .errors
                .iter()
                .any(|error| error.code == "S06")
        );
    }

    #[test]
    fn permits_ordering_inside_generic_functions() {
        let report = analyze("fn max[T](a: T, b: T) T { if (a > b) { ret a; } ret b; }");
        assert!(
            report.errors.is_empty(),
            "generic ordering must remain available to generic helper bodies: {:?}",
            report.errors
        );
    }

    #[test]
    fn reports_type_mismatch_in_var() {
        let report = analyze(
            r#"
fn main() void {
    var x: bool = "not a bool";
}
    "#,
        );
        assert!(
            report
                .errors
                .iter()
                .any(|e| e.message.contains("type mismatch"))
        );
    }

    #[test]
    fn reports_readable_type_names_in_errors() {
        let report = analyze(
            r#"
fn main() void {
    const x: i32 = "";
}
"#,
        );

        let combined = report
            .errors
            .iter()
            .map(|e| e.message.clone())
            .collect::<Vec<_>>()
            .join("\n");

        assert!(combined.contains("declared i32"));
        assert!(combined.contains("got &str"));
        assert!(!combined.contains("Int32"));
        assert!(!combined.contains("Str"));
    }

    #[test]
    fn reports_unknown_identifier() {
        let report = analyze(
            r#"
fn main() void {
    x = 1;
}
"#,
        );

        assert!(
            report
                .errors
                .iter()
                .any(|e| e.message.contains("unknown identifier 'x'"))
        );
    }

    #[test]
    fn reports_duplicate_local_declaration() {
        let report = analyze(
            r#"
fn main() void {
    var x: i32 = 1;
    var x: i32 = 2;
}
"#,
        );

        assert!(
            report
                .errors
                .iter()
                .any(|e| e.message.contains("duplicate declaration 'x'"))
        );
    }

    #[test]
    fn warns_for_unused_import_with_dot_path() {
        let report = analyze(
            r#"
import std.io.stdout;

fn main() void {
    const x: i32 = 1;
}
"#,
        );

        assert!(
            report
                .warnings
                .iter()
                .any(|w| w.message.contains("unused import 'stdout'")
                    && w.message.contains("std.io.stdout"))
        );
        assert!(report.unused_imports.contains(&"std.io.stdout".to_string()));
    }

    #[test]
    fn tracks_used_imports_with_dot_path() {
        let report = analyze(
            r#"
import std.io.stdout;

fn main() void {
    stdout.println("ok");
}
"#,
        );

        assert!(report.used_imports.contains(&"std.io.stdout".to_string()));
    }

    #[test]
    fn module_qualified_call_marks_import_used() {
        let report = analyze(
            r#"
import mymod;

fn foo(x: i32) i32 {
    ret x;
}

fn main() void {
    const y: i32 = mymod.foo(1);
}
"#,
        );

        assert!(report.errors.is_empty());
        assert!(report.used_imports.contains(&"mymod".to_string()));
    }

    #[test]
    fn reports_use_before_initialization() {
        let report = analyze(
            r#"
fn main() void {
    var x: i32;
    const y: i32 = x;
}
"#,
        );

        assert!(
            report
                .errors
                .iter()
                .any(|e| e.message.contains("before initialization"))
        );
    }

    #[test]
    fn warns_about_unreachable_code_after_return() {
        let report = analyze(
            r#"
fn main() void {
    ret;
    var x: i32 = 1;
}
"#,
        );

        assert!(
            report
                .warnings
                .iter()
                .any(|w| w.message.contains("unreachable code"))
        );
    }

    #[test]
    fn warns_about_unreachable_after_if_else_both_return() {
        let report = analyze(
            r#"
fn main() void {
    if (true) {
        ret;
    } else {
        ret;
    }
    var x: i32 = 1;
}
"#,
        );

        assert!(
            report
                .warnings
                .iter()
                .any(|w| w.message.contains("unreachable code"))
        );
    }

    #[test]
    fn warns_about_unused_local_variable() {
        let report = analyze(
            r#"
fn main() void {
    var x: i32 = 1;
}
"#,
        );

        assert!(
            report
                .warnings
                .iter()
                .any(|w| w.message.contains("unused variable 'x'"))
        );
    }

    #[test]
    fn warns_about_unused_function() {
        let report = analyze(
            r#"
fn helper() void {
    ret;
}

fn main() void {
    ret;
}
"#,
        );

        assert!(
            report
                .warnings
                .iter()
                .any(|w| w.message.contains("unused function 'helper'"))
        );
    }

    /// Plan C20ko: the symbols of a scope are a hash map, whose order changed
    /// the order of the warnings from run to run.
    #[test]
    fn unused_warnings_follow_the_source() {
        let names = ["gamma", "alpha", "eta", "beta", "zeta", "delta", "theta", "epsilon"];
        let functions: String = names.iter().map(|name| format!("fn {name}() void {{ }}\n")).collect();
        let locals: String = names.iter().map(|name| format!("    const {name}1 = 1;\n")).collect();
        let report = analyze(&format!("{functions}fn main() void {{\n{locals}}}\n"));
        let messages = |code: &str| -> Vec<String> {
            report.warnings.iter().filter(|w| w.code == code).map(|w| w.message.clone()).collect()
        };
        assert_eq!(messages("W03"), names.map(|name| format!("unused function '{name}'")));
        assert_eq!(messages("W01"), names.map(|name| format!("unused const '{name}1'")));
    }

    /// Maintainer report 2026-12-01: a `free` hook runs from generated
    /// cleanup code, so it is used even with no explicit call; a non-hook
    /// method named the same on another receiver shape still warns.
    #[test]
    fn drop_hooks_are_not_unused_functions() {
        let report = analyze(
            r#"
struct Token { id: i32 }
impl Token { fn free(self: Token) void { } }
struct Other { id: i32 }
impl Other { fn free(self: &Other) void { } }
fn main() i32 {
    const t = Token { id: 1 };
    const o = Other { id: 2 };
    ret 0;
}
"#,
        );
        let unused: Vec<_> = report
            .warnings
            .iter()
            .filter(|w| w.code == "W03")
            .map(|w| w.message.clone())
            .collect();
        assert_eq!(unused, vec!["unused function 'Other.free'".to_string()], "{unused:?}");
    }

    #[test]
    fn accepts_bitwise_operators_on_integers() {
        let report = analyze(
            r#"
fn main() void {
    var a: i32 = 1 & 2;
    var b: i32 = 3 | 4;
    var c: i32 = 5 ^ 6;
    var d: i32 = 7 << 1;
    var e: i32 = 8 >> 1;
    ret;
}
"#,
        );
        assert!(report.errors.is_empty());
    }

    #[test]
    fn accepts_bitwise_operators_on_bools() {
        let report = analyze(
            r#"
fn main() void {
    var a: bool = true & false;
    var b: bool = true | false;
    var c: bool = true ^ false;
    ret;
}
"#,
        );
        assert!(report.errors.is_empty());
    }

    #[test]
    fn reports_type_mismatch_in_bitwise_op() {
        let report = analyze(
            r#"
fn main() void {
    var a: i32 = 1 & "oops";
}
"#,
        );
        assert!(
            report
                .errors
                .iter()
                .any(|e| e.message.contains("type mismatch"))
        );
    }

    #[test]
    fn accepts_else_if_chain() {
        let report = analyze(
            r#"
fn main() void {
    var x: i32 = 1;
    if (x == 1) {
        x = 2;
    } else if (x == 2) {
        x = 3;
    } else {
        x = 4;
    }
}
"#,
        );
        assert!(report.errors.is_empty());
    }

    #[test]
    fn reports_non_bool_else_if_condition() {
        let report = analyze(
            r#"
fn main() void {
    if (true) {
        ret;
    } else if ("not a bool") {
        ret;
    }
}
"#,
        );
        assert!(
            report
                .errors
                .iter()
                .any(|e| e.message.contains("if condition must be bool"))
        );
    }

    #[test]
    fn records_expression_annotations_and_const_eval() {
        let report = analyze(
            r#"
fn main() void {
    const x: i32 = 1 + 2;
}
"#,
        );

        assert!(!report.annotated_exprs.is_empty());
        assert!(
            report
                .constant_evaluations
                .iter()
                .any(|entry| entry.value == ConstValue::Int(3))
        );
    }

    #[test]
    fn identifier_annotations_retain_the_resolved_declaration_span() {
        let source = r#"
fn first() i32 {
    const value: i32 = 1;
    ret value;
}
fn main() i32 {
    const value: i32 = 2;
    ret value;
}
"#;
        let report = analyze(source);
        let use_start = source
            .rfind("value;")
            .map(|byte| source[..byte].chars().count())
            .expect("main value use");
        let declaration_start = source
            .rfind("const value")
            .map(|byte| source[..byte].chars().count())
            .expect("main value declaration");
        let annotation = report
            .annotated_exprs
            .iter()
            .find(|annotation| annotation.span.start == use_start)
            .expect("identifier annotation");

        assert_eq!(
            annotation
                .resolved_binding
                .as_ref()
                .map(|binding| binding.span.start),
            Some(declaration_start)
        );
        assert_eq!(annotation.binding_span, Some(annotation.span));
    }

    #[test]
    fn call_annotations_retain_only_the_callee_binding_span() {
        let source = r#"
fn helper(value: i32) i32 { ret value; }
fn main() i32 { ret helper(42); }
"#;
        let report = analyze(source);
        let call_start = source
            .find("helper(42)")
            .map(|byte| source[..byte].chars().count())
            .expect("call start");
        let annotation = report
            .annotated_exprs
            .iter()
            .find(|annotation| annotation.span.start == call_start)
            .expect("call annotation");

        assert_eq!(
            annotation.binding_span.map(|span| span.start),
            Some(call_start)
        );
        assert_eq!(
            annotation.binding_span.map(|span| span.end - span.start),
            Some("helper".chars().count())
        );
        let declaration = report
            .binding_declarations
            .iter()
            .find(|declaration| declaration.binding.name == "helper")
            .expect("function declaration");
        assert_eq!(
            declaration.name_span.start,
            source
                .find("helper(value")
                .map(|byte| source[..byte].chars().count())
                .expect("function name")
        );
        assert_eq!(declaration.name_span.end - declaration.name_span.start, 6);
    }

    #[test]
    fn records_only_the_accepted_top_level_function_declaration() {
        let report = analyze(
            r#"
fn duplicate() void {}
fn duplicate() void {}
"#,
        );

        assert!(
            report
                .errors
                .iter()
                .any(|error| error.message.contains("duplicate declaration 'duplicate'"))
        );
        assert_eq!(
            report
                .binding_declarations
                .iter()
                .filter(|declaration| declaration.binding.name == "duplicate")
                .count(),
            1
        );
    }

    #[test]
    fn records_exact_import_selector_and_alias_spans_for_a_function_binding() {
        let module = "pub fn apply(value: i32) i32 { ret value; }\n";
        let main = "import helpers.apply as local;\nfn main() i32 { ret local(1); }\n";
        let report = analyze_module_pair(module, main);
        let import = report
            .binding_imports
            .iter()
            .find(|import| import.local_name == "local")
            .expect("function import");
        let main_offset = module.chars().count() + 1;

        assert_eq!(import.binding.name, "helpers.apply");
        assert_eq!(
            import.selector_span.start,
            main_offset
                + main
                    .find("apply")
                    .map(|byte| main[..byte].chars().count())
                    .expect("import selector")
        );
        assert_eq!(
            import.alias_span.map(|span| span.start),
            Some(
                main_offset
                    + main
                        .find("local;")
                        .map(|byte| main[..byte].chars().count())
                        .expect("import alias")
            )
        );
    }

    #[test]
    fn import_occurrences_use_the_resolved_bare_fallback_identity() {
        let report = analyze_module_pair(
            "@export pub fn apply(value: i32) i32 { ret value; }\n",
            "import helpers.apply as local;\nfn main() i32 { ret local(1); }\n",
        );
        let import = report
            .binding_imports
            .iter()
            .find(|import| import.local_name == "local")
            .expect("function import");

        assert_eq!(import.binding.name, "apply");
    }

    #[test]
    fn repeated_imports_keep_the_target_declaration_identity() {
        let module = "pub fn apply(value: i32) i32 { ret value; }\n";
        let report = analyze_module_pair(
            module,
            "import helpers.apply;\nimport helpers.apply;\nfn main() i32 { ret apply(1); }\n",
        );
        let imports: Vec<_> = report
            .binding_imports
            .iter()
            .filter(|import| import.binding.name == "helpers.apply")
            .collect();

        assert_eq!(imports.len(), 2);
        let declaration = report
            .binding_declarations
            .iter()
            .find(|declaration| declaration.binding.name == "helpers.apply")
            .expect("function declaration");
        assert!(
            imports
                .iter()
                .all(|import| import.binding.span == declaration.binding.span)
        );
    }

    #[test]
    fn detects_inline_candidates() {
        let report = analyze(
            r#"
fn helper(a: i32) i32 {
    ret a;
}

fn main() void {
    helper(1);
        helper(2);
}
"#,
        );

        assert!(report.inline_candidates.iter().any(|c| c.name == "helper"));
    }

    #[test]
    fn skips_inline_candidates_for_recursive_function() {
        let report = analyze(
            r#"
fn recurse(x: i32) i32 {
    ret recurse(x);
}

fn main() void {
    recurse(1);
}
"#,
        );

        assert!(!report.inline_candidates.iter().any(|c| c.name == "recurse"));
    }

    #[test]
    fn reports_non_exhaustive_match_for_enum() {
        let report = analyze(
            r#"
enum Option[T] {
    Some(T),
    None,
}

fn unwrap_or_fail(x: Option[i32]) i32 {
    ret match x {
        Some(v): v,
    };
}
"#,
        );

        assert!(
            report
                .errors
                .iter()
                .any(|e| e.message.contains("non-exhaustive match"))
        );
        assert_eq!(report.exhaustiveness_checks, 1);
        assert_eq!(report.non_exhaustive_matches.len(), 1);
    }

    #[test]
    fn accepts_exhaustive_match_for_enum() {
        let report = analyze(
            r#"
enum Option[T] {
    Some(T),
    None,
}

fn unwrap_or_zero(x: Option[i32]) i32 {
    ret match x {
        Some(v): v,
        None: 0,
    };
}
"#,
        );

        assert!(
            !report
                .errors
                .iter()
                .any(|e| e.message.contains("non-exhaustive match"))
        );
        assert_eq!(report.exhaustiveness_checks, 1);
    }

    #[test]
    fn warns_on_duplicate_match_arm() {
        let report = analyze(
            r#"
enum Color {
    Red,
    Blue,
}

fn color_value(c: Color) i32 {
    ret match c {
        Red: 1,
        Red: 2,
        Blue: 3,
    };
}
"#,
        );

        assert!(
            report
                .warnings
                .iter()
                .any(|w| w.message.contains("already covered"))
        );
    }

    #[test]
    fn exposes_structured_semantic_output_sections() {
        let report = analyze(
            r#"
import std.io.stdout;

fn helper(a: i32) i32 {
    ret a + 1;
}

fn main() void {
    const y: i32 = helper(41);
    stdout.println("{}", y);
}
"#,
        );

        assert_eq!(report.annotated_program.item_count, 3);
        assert_eq!(
            report.annotated_program.expr_annotations.len(),
            report.annotated_exprs.len()
        );
        assert!(!report.symbol_table.entries.is_empty());
        assert!(
            report
                .symbol_table
                .entries
                .iter()
                .any(|e| e.name == "helper")
        );

        let import = report
            .used_imports_map
            .get("std.io.stdout")
            .expect("used import map should contain stdout import");
        assert_eq!(import.local_name, "stdout");
        assert!(import.used);

        assert!(
            report
                .optimization_hints
                .inline_candidates
                .iter()
                .any(|c| c.name == "helper")
        );
        assert!(
            report
                .dependency_graph
                .edges
                .iter()
                .any(|edge| edge.kind == DependencyKind::Import
                    && edge.from == "__program__"
                    && edge.to == "std.io.stdout")
        );
        assert!(report.dependency_graph.edges.iter().any(|edge| {
            edge.kind == DependencyKind::Call && edge.from == "main" && edge.to == "helper"
        }));
        assert_eq!(
            report
                .dependency_graph
                .calls_from
                .get("main")
                .map(Vec::as_slice),
            Some(["helper".to_string()].as_slice())
        );
    }

    #[test]
    fn reports_import_name_conflicts_explicitly() {
        let report = analyze(
            r#"
import std.io.stdout;
import std.net.stdout;

fn main() void {
    ret;
}
"#,
        );

        assert!(
            report
                .errors
                .iter()
                .any(|e| e.message.contains("import name conflict for 'stdout'"))
        );
    }

    #[test]
    fn builtin_option_some_and_none_resolve_without_declaration() {
        let report = analyze(
            r#"
fn wrap(x: i32) Option[i32] {
    ret Some(x);
}

fn empty() Option[i32] {
    ret None();
}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "unexpected errors: {:?}",
            report.errors
        );
    }

    #[test]
    fn sum_constructors_inherit_the_surrounding_generic_type() {
        let report = analyze(
            r#"
fn first() Option[usize] {
    ret Some(0);
}

fn success() Result[usize, str] {
    ret Ok(1);
}

fn failure() Result[usize, str] {
    ret Err("failed");
}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "unexpected errors: {:?}",
            report.errors
        );
    }

    #[test]
    fn sum_constructor_payload_closures_are_owned_by_their_holder() {
        // Plan item 41: `Option[fn(i32) i32]` owns its closure.
        let report = analyze(
            r#"
fn callback() Option[fn(i32) i32] {
    ret Some(|value| value + 1);
}
"#,
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        // A reference to a closure only borrows it (D-038 item 8).
        let report = analyze("struct Many { all: &fn(i32) i32 } fn main() void {}");
        assert!(report.errors.is_empty(), "{:?}", report.errors);
    }

    #[test]
    fn partial_result_constructor_requires_context() {
        let report = analyze(
            r#"
fn main() void {
    var result = Ok(1);
}
"#,
        );
        assert!(report.errors.iter().any(|error| {
            error.code == "S14" && error.message.contains("complete runtime type")
        }));
    }

    #[test]
    fn builtin_none_bare_ident_inherits_context() {
        let report = analyze(
            r#"
fn get_none() Option[i32] {
    ret None;
}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "unexpected errors: {:?}",
            report.errors
        );
    }

    #[test]
    fn inferred_none_is_rejected_before_it_can_change_payload_type() {
        let report = analyze(
            r#"
fn main() void {
    var value = None;
    value = Some(1);
    var text: Option[str] = value;
}
"#,
        );
        assert!(report.errors.iter().any(|error| {
            error.code == "S14" && error.message.contains("complete runtime type")
        }));
    }

    #[test]
    fn local_named_none_is_not_typed_as_option() {
        let report = analyze(
            r#"
fn callback() i32 { ret 7; }

fn main() void {
    var None: fn() i32 = callback;
    var selected: fn() i32 = None;
}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "user-defined None should remain a function value: {:?}",
            report.errors
        );
    }

    #[test]
    fn builtin_result_ok_and_err_resolve_without_declaration() {
        let report = analyze(
            r#"
fn succeed(x: i32) Result[i32, str] {
    ret Ok(x);
}

fn fail(msg: str) Result[i32, str] {
    ret Err(msg);
}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "unexpected errors: {:?}",
            report.errors
        );
    }

    #[test]
    fn builtin_option_exhaustiveness_check_works() {
        let report = analyze(
            r#"
fn unwrap_or_zero(x: Option[i32]) i32 {
    ret match x {
        Some(v): v,
        None: 0,
    };
}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "unexpected errors: {:?}",
            report.errors
        );
        assert_eq!(report.exhaustiveness_checks, 1);
    }

    #[test]
    fn builtin_option_non_exhaustive_match_is_caught() {
        let report = analyze(
            r#"
fn bad_match(x: Option[i32]) i32 {
    ret match x {
        Some(v): v,
    };
}
"#,
        );
        assert!(
            report
                .errors
                .iter()
                .any(|e| e.message.contains("non-exhaustive match")),
            "expected non-exhaustive match error"
        );
    }

    #[test]
    fn builtin_result_exhaustiveness_check_works() {
        let report = analyze(
            r#"
fn handle(x: Result[i32, str]) i32 {
    ret match x {
        Ok(v): v,
        Err(e): 0,
    };
}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "unexpected errors: {:?}",
            report.errors
        );
        assert_eq!(report.exhaustiveness_checks, 1);
    }

    #[test]
    fn redefining_builtin_type_is_an_error() {
        let report = analyze(
            r#"
enum Option[T] {
    Some(T),
    None,
}

fn main() void {}
"#,
        );
        assert!(
            report
                .errors
                .iter()
                .any(|e| e.message.contains("duplicate declaration 'Option'")),
            "expected duplicate declaration error for Option"
        );
    }

    #[test]
    fn compound_assign_ops_are_valid() {
        let report = analyze(
            r#"
fn main() void {
    var x: i32 = 0;
    x += 1;
    x -= 1;
    x *= 2;
    x /= 2;
    x %= 3;
}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "unexpected errors: {:?}",
            report.errors
        );
    }

    #[test]
    fn compound_assign_on_const_is_error() {
        let report = analyze(
            r#"
fn main() void {
    const x: i32 = 1;
    x += 1;
}
"#,
        );
        assert!(
            report
                .errors
                .iter()
                .any(|e| e.message.contains("cannot assign to const")),
            "expected const assign error"
        );
    }

    #[test]
    fn const_fields_are_immutable_after_construction() {
        let report = analyze(
            r#"
struct Config { const n: i32, retries: i32 }
impl Config {
    fn bump(self: &Config!) void { self.retries += 1; self.n = 3; }
}
fn main() void {
    var c = Config { n: 1, retries: 2 };
    c.retries = 5;
    c.n = 7;
    c.n += 1;
    c.n++;
    c.bump();
}
"#,
        );
        let const_field_errors = report
            .errors
            .iter()
            .filter(|e| e.code == "S07" && e.message == "cannot assign to const field `n`")
            .count();
        assert_eq!(const_field_errors, 4, "{:?}", report.errors);
        assert_eq!(report.errors.len(), 4, "{:?}", report.errors);
    }

    #[test]
    fn ignore_categories_cover_the_function_body() {
        let report = analyze(
            r#"
@ignore(unused_vars)
fn quiet_vars(x: i32) void { const q: i32 = 1; }
@ignore
fn quiet_all(y: i32) void { const r: i32 = 1; }
@ignore(dead_code)
fn quiet_dead(z: i32) void { const s: i32 = 1; }
fn loud(w: i32) void { const t: i32 = 1; }
fn main() void { quiet_vars(1); quiet_all(1); loud(1); }
"#,
        );
        let warned: Vec<&str> = report
            .warnings
            .iter()
            .map(|warning| warning.message.as_str())
            .collect();
        for quiet in ["'x'", "'q'", "'y'", "'r'", "quiet_dead"] {
            assert!(!warned.iter().any(|message| message.contains(quiet)), "{quiet}: {warned:?}");
        }
        for loud in ["unused parameter 'z'", "unused const 's'", "unused parameter 'w'", "unused const 't'"] {
            assert!(warned.contains(&loud), "{loud}: {warned:?}");
        }
    }

    #[test]
    fn mixed_signedness_and_int_bool_bitwise_are_rejected() {
        let report = analyze(
            r#"
fn a() i64 { ret -1; }
fn b() u64 { ret 1; }
fn n() usize { ret 3; }
fn i() i32 { ret 2; }
fn main() void {
    const eq: bool = b() == a();
    const sum: usize = n() + i();
    const fine: usize = n() + 1;
    const wide: i64 = a() + i();
    const shift: u64 = b() << i();
    const mixed: i32 = 6 & true;
    const flag: bool = true ^ false;
}
"#,
        );
        let messages: Vec<&str> = report.errors.iter().map(|e| e.message.as_str()).collect();
        assert_eq!(
            messages,
            vec![
                "mixed signedness: u64 and i64; convert one operand explicitly with `as`",
                "mixed signedness: usize and i32; convert one operand explicitly with `as`",
                "`&` requires integer pairs or bool pairs, got i32 and bool",
            ],
            "{:?}",
            report.errors
        );
    }

    #[test]
    fn qo_arguments_cannot_borrow() {
        let report = analyze(
            r#"
fn work(r: &i32!) i32 { *r = 5; ret 0; }
fn text(t: str) usize { ret t.len(); }
fn main() void {
    var x: i32 = 1;
    const a = qo work(&x!);
    const b = qo text("literal");
}
"#,
        );
        let borrowed = report
            .errors
            .iter()
            .filter(|e| e.code == "S10" && e.message.contains("`qo` argument"))
            .count();
        assert_eq!(borrowed, 1, "{:?}", report.errors);
    }

    #[test]
    fn nested_refutable_payloads_count_toward_exhaustiveness() {
        let report = analyze(
            r#"
enum E { A(i32), B }
fn get() Option[Option[i32]] { Some(None) }
fn e() E { E.A(5) }
fn main() void {
    const full: i32 = match get() { Some(Some(x)): x, Some(None): 1, None: 0 };
    const gap: i32 = match get() { Some(Some(x)): x, None: 0 };
    const literal: i32 = match e() { E.A(1): 1, E.B: 2 };
    const covered: i32 = match e() { E.A(1): 1, E.A(n): n, E.B: 2 };
}
"#,
        );
        let messages: Vec<&str> = report.errors.iter().map(|e| e.message.as_str()).collect();
        assert_eq!(
            messages,
            vec![
                "non-exhaustive match for enum 'Option': missing [Option.Some]",
                "non-exhaustive match for enum 'E': missing [E.A]",
            ],
            "{:?}",
            report.errors
        );
    }

    #[test]
    fn binding_patterns_take_the_scrutinee_type() {
        let report = analyze(
            r#"
fn get() i32 { ret 12; }
fn main() void {
    const a: i32 = match get() { x if x > 10: x, _: 0 };
    const b: i32 = match get() + 1 { y: y * 2 };
}
"#,
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);
    }

    #[test]
    fn fields_of_const_bindings_are_immutable() {
        let report = analyze(
            r#"
struct Inner { v: i32 }
struct Outer { inner: Inner }
fn main() void {
    const fixed = Outer { inner: Inner { v: 1 } };
    fixed.inner.v = 2;
    var open = Outer { inner: Inner { v: 1 } };
    open.inner.v = 3;
}
"#,
        );
        assert_eq!(report.errors.len(), 1, "{:?}", report.errors);
        assert_eq!(report.errors[0].message, "cannot assign to a field of const 'fixed'");
    }

    #[test]
    fn a_bad_element_of_a_trait_object_array_is_reported_once() {
        // C20fc review: the declaration reported the whole literal again
        // (`declared [dyn Val; 2], got [K; 2]`) after its bad element.
        let report = analyze(
            r#"
trait Val { fn get(self: &Self) i64; }
struct K { a: i64 }
impl Val for K { fn get(self: &K) i64 { ret self.a; } }
fn main() void {
    const d: [dyn Val; 2] = [K { a: 1 }, true];
}
"#,
        );
        assert_eq!(report.errors.len(), 1, "{:?}", report.errors);
        assert_eq!(report.errors[0].message, "array element type mismatch: expected dyn Val, got bool");
    }

    #[test]
    fn postfix_increment_is_valid() {
        let report = analyze(
            r#"
fn main() void {
    var x: i32 = 0;
    x++;
    x--;
}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "unexpected errors: {:?}",
            report.errors
        );
    }

    #[test]
    fn prefix_increment_is_valid() {
        let report = analyze(
            r#"
fn main() void {
    var x: i32 = 0;
    ++x;
    --x;
}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "unexpected errors: {:?}",
            report.errors
        );
    }

    #[test]
    fn inc_dec_on_bool_is_error() {
        let report = analyze(
            r#"
fn main() void {
    var flag: bool = false;
    flag++;
}
"#,
        );
        assert!(
            report
                .errors
                .iter()
                .any(|e| e.message.contains("++ / -- not valid")),
            "expected inc/dec type error"
        );
    }

    #[test]
    fn inc_dec_on_const_is_error() {
        let report = analyze(
            r#"
fn main() void {
    const x: i32 = 1;
    x++;
}
"#,
        );
        assert!(
            report
                .errors
                .iter()
                .any(|e| e.message.contains("cannot assign to const")),
            "expected const assign error"
        );
    }

    #[test]
    fn compound_assign_on_index_expression_is_valid() {
        let report = analyze(
            r#"
fn main() void {
    var arr = [1, 2, 3];
    arr[0] += 10;
    (arr[1]) -= 1;
}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "unexpected errors: {:?}",
            report.errors
        );
    }

    #[test]
    fn cfg_target_family_groups_unix_targets() {
        use crate::parser::ast::{AttrArg, AttrVal, Attribute};
        use crate::semantic::item_should_include_for;
        let family = |value: &str| {
            vec![Attribute {
                name: "cfg".to_string(),
                args: vec![AttrArg::KeyValue(
                    "target_family".to_string(),
                    AttrVal::Str(value.to_string()),
                )],
                span: crate::parser::ast::Span::new(0, 0, 0, 0),
            }]
        };
        for (os, unix) in [("linux", true), ("netbsd", true), ("windows", false), ("none", false)] {
            assert_eq!(item_should_include_for(&family("unix"), os, "x86_64", "sysv"), unix, "{os}");
        }
        assert!(item_should_include_for(&family("windows"), "windows", "x86_64", "win64"));
        assert!(!item_should_include_for(&family("windows"), "linux", "x86_64", "sysv"));
    }

    #[test]
    fn raw_pointers_are_read_only_unless_exclusive() {
        let errors = |source: &str| -> Vec<String> {
            analyze(source)
                .errors
                .iter()
                .map(|error| format!("{} {}", error.code, error.message))
                .collect()
        };
        // Writes need `*T!`; reads work through either.
        let rejected = errors(
            "unsafe fn write(p: *i32) void { *p = 1; (*p)++; *(p as *u8) = 0; }",
        );
        assert_eq!(rejected.iter().filter(|e| e.contains("read-only raw pointer")).count(), 3, "{rejected:?}");
        assert!(errors("unsafe fn write(p: *i32!) i32 { *p = 1; (*p)++; *(p as *u8!) = 0; ret *p; }").is_empty());
        // `*T!` passes as `*T`, never the reverse; `as *T!` is explicit.
        assert!(errors("unsafe fn take(p: *u8) void {} unsafe fn give(p: *u8!) void { take(p); }").is_empty());
        let upgrade = errors("unsafe fn take(p: *u8!) void {} unsafe fn give(p: *u8) void { take(p); }");
        assert!(upgrade.iter().any(|e| e.starts_with("S08")), "{upgrade:?}");
        assert!(errors("unsafe fn take(p: *u8!) void {} unsafe fn give(p: *u8) void { take(p as *u8!); }").is_empty());
        // Only the literal 0 is a pointer; an integer value is not.
        assert!(errors("fn main() void { const p: *u8 = 0; }").is_empty());
        let integer = errors("fn main() void { const a: usize = 8; const p: *u8 = a; }");
        assert!(integer.iter().any(|e| e.starts_with("S01")), "{integer:?}");
        // `&x` is a `*T`; only `&x!` is a `*T!`.
        let shared = errors("unsafe fn bump(p: *i32!) void {} fn main() void { var x: i32 = 0; unsafe { bump(&x); } }");
        assert!(shared.iter().any(|e| e.starts_with("S08")), "{shared:?}");
        assert!(errors("unsafe fn bump(p: *i32!) void {} fn main() void { var x: i32 = 0; unsafe { bump(&x!); } }").is_empty());
        // A raw pointer has no fields or elements: `(*p).x`, never `p.x`.
        let projected = errors("struct S { x: i32 } unsafe fn f(p: *S!, q: *i32!) void { p.x = 7; q[0] = 1; }");
        assert_eq!(projected.iter().filter(|e| e.starts_with("S11")).count(), 2, "{projected:?}");
        // Access is invariant inside references and generic arguments.
        let nested = errors("unsafe fn g(r: &*u8!) void {} fn main() void { const p: *u8 = 0; unsafe { g(&p); } }");
        assert!(!nested.is_empty(), "&*u8 must not pass as &*u8!");
        let generic = errors("struct W[T] { v: T } unsafe fn g(r: W[*u8!]) void {} fn main() void { const p: *u8 = 0; const w: W[*u8] = W { v: p }; unsafe { g(w); } }");
        assert!(!generic.is_empty(), "W[*u8] must not pass as W[*u8!]");
        // Branches of either access give the read-only pointer, in any order.
        assert!(errors("unsafe fn pick(c: bool, a: *u8!, b: *u8) *u8 { if c { a } else { b } }").is_empty());
        assert!(errors("unsafe fn pick(c: bool, a: *u8!, b: *u8) *u8 { if c { b } else { a } }").is_empty());
    }

    #[test]
    fn writable_pointer_types_print_as_they_parse() {
        for spelling in ["*u8!", "**u8", "**u8!", "* *u8!", "* *u8!!", "&*u8!", "*&u8!!"] {
            let source = format!("unsafe fn f(p: {spelling}) void {{}}");
            let program = crate::parser::Parser::new(crate::lexer::Lexer::new(&source).tokenize())
                .parse()
                .unwrap();
            let crate::parser::ast::ItemKind::Fn { params, .. } = &program.items[0].node else {
                panic!("expected a function");
            };
            let printed = params[0].ty.node.to_string();
            let reparsed_source = format!("unsafe fn f(p: {printed}) void {{}}");
            let reparsed = crate::parser::Parser::new(crate::lexer::Lexer::new(&reparsed_source).tokenize())
                .parse()
                .unwrap();
            let crate::parser::ast::ItemKind::Fn { params: again, .. } = &reparsed.items[0].node else {
                panic!("expected a function");
            };
            assert_eq!(format!("{:?}", params[0].ty.node).replace(char::is_numeric, ""),
                format!("{:?}", again[0].ty.node).replace(char::is_numeric, ""), "{spelling} printed as {printed}");
        }
    }

    #[test]
    fn inc_dec_on_parenthesized_deref_is_valid() {
        let report = analyze(
            r#"
unsafe fn bump(p: *i32!) void {
    (*p)++;
    --(*p);
}

fn main() void {
    var x: i32 = 0;
    unsafe { bump(&x!); }
}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "unexpected errors: {:?}",
            report.errors
        );
    }

    #[test]
    fn raw_pointer_does_not_implicitly_become_safe_reference() {
        let span = Span::new(0, 0, 0, 0);
        let scalar = Spanned::new(TypeKind::Int32, span);
        let analyzer = Analyzer::new();
        assert!(!analyzer.types_compatible(
            &TypeKind::Ref {
                inner: Box::new(scalar.clone()),
            },
            &TypeKind::RawPtr {
                inner: Box::new(scalar),
                exclusive: false,
            },
        ));
        let report = analyze(
            r#"
fn main() void {
    var raw: *i32 = 0;
    var safe: &i32 = raw;
}
"#,
        );
        assert!(
            report.errors.iter().any(|error| error.code == "S01"),
            "raw pointer assignment unexpectedly succeeded: {:?}",
            report.errors
        );
    }

    #[test]
    fn shared_reference_cannot_be_used_as_assignment_target() {
        let report = analyze(
            r#"
struct Pair { left: i32, right: i32, }
fn main() void {
    var value: i32 = 1;
    var shared = &value;
    *shared = 2;

    var point = Pair { left: 1, right: 2 };
    var shared_point = &point;
    (*shared_point).left += 1;
}
"#,
        );
        assert!(
            report
                .errors
                .iter()
                .any(|error| { error.code == "S07" && error.message.contains("shared reference") })
        );
    }

    #[test]
    fn exclusive_references_require_mutable_places_and_preserve_exclusivity() {
        let valid = analyze(
            r#"
fn main() void {
    var mut: i32 = 0;
    var value: i32 = 1;
    var reference: &i32! = &value!;
    *reference = 2;
}
"#,
        );
        assert!(
            valid.errors.is_empty(),
            "valid exclusive reference was rejected: {:?}",
            valid.errors
        );

        let generic = analyze(
            "fn inspect[T](value: &T!) void {} fn accept(value: &i32) void {} fn main() void { var value: i32 = 1; inspect[i32](&value!); }",
        );
        assert!(
            generic.errors.is_empty(),
            "exclusive generic argument was not specialized: {:?}",
            generic.errors
        );

        let shared_coercion = analyze(
            "fn accept(value: &i32) void {} fn main() void { var value: i32 = 1; accept(&value!); }",
        );
        assert!(
            shared_coercion.errors.is_empty(),
            "exclusive reference did not coerce to a shared reference: {:?}",
            shared_coercion.errors
        );

        for source in [
            "fn main() void { const value: i32 = 1; var reference: &i32! = &value!; }",
            "fn main() void { var value: i32 = 1; var reference: &i32! = &value!; value = 2; const after: i32 = *reference; }",
            "fn main() void { var value: i32 = 1; var shared: &i32 = &value; var exclusive: &i32! = &value!; const after: i32 = *shared; }",
            "fn main() void { var value: i32 = 1; var exclusive: &i32! = &value!; var shared: &i32 = &value; const after: i32 = *exclusive; }",
        ] {
            let report = analyze(source);
            assert!(
                report
                    .errors
                    .iter()
                    .any(|error| error.code == "S07" || error.code == "S10"),
                "exclusive-reference violation was accepted: {source}\n{:?}",
                report.errors
            );
        }

        let consuming_destructor = analyze(
            r#"
struct Inner { value: i32, }
struct Outer { inner: Inner, }
impl Inner { fn free(self: Inner) void {} }
impl Outer { fn free(self: Outer) void { self.inner.free(); } }
fn main() void { var value = Outer { inner: Inner { value: 1 } }; value.free(); }
"#,
        );
        assert!(
            consuming_destructor.errors.is_empty(),
            "a consuming destructor must be able to dispose its owned fields: {:?}",
            consuming_destructor.errors
        );
    }

    #[test]
    fn destructor_field_moves_are_tracked() {
        let report = analyze(
            r#"
struct Res { id: i32, }
impl Res { fn free(self: Res) void {} }
fn take(r: Res) void {}
struct P { r: Res, q: Res, }
impl P {
    fn free(self: P) void {
        take(self.r);
        const id: i32 = self.r.id;
        self.q.free();
        take(self.q);
    }
}
fn main() void {}
"#,
        );
        let moved = report
            .errors
            .iter()
            .filter(|error| error.code == "S10" && error.message.starts_with("use of moved field `self."))
            .count();
        assert_eq!(moved, 2, "{:?}", report.errors);
    }

    #[test]
    fn dyn_trait_methods_follow_their_declared_receiver() {
        let report = analyze(
            r#"
struct Res { id: i32, }
trait Bump { fn bump(self: &Self!) void; fn read(self: &Self) i32; }
impl Bump for Res { fn bump(self: &Res!) void { self.id = self.id + 1; } fn read(self: &Res) i32 { ret self.id; } }
fn shared_read(r: &dyn Bump) i32 { ret r.read(); }
fn shared_bump(r: &dyn Bump) void { r.bump(); }
fn exclusive(r: &dyn Bump!) i32 { r.bump(); ret r.read(); }
fn main() void {}
"#,
        );
        let messages: Vec<&str> = report.errors.iter().map(|e| e.message.as_str()).collect();
        assert_eq!(
            messages,
            vec!["method `bump` takes an exclusive receiver (`&Self!`); call it through `&value!`, not a shared reference"],
            "{:?}",
            report.errors
        );
    }

    #[test]
    fn library_builds_do_not_warn_about_their_public_api() {
        let library = analyze("pub fn api() i32 { ret 1; }\nfn helper() i32 { ret 2; }\n");
        let unused: Vec<_> = library.warnings.iter().filter(|w| w.code == "W03").map(|w| w.message.clone()).collect();
        assert_eq!(unused, vec!["unused function 'helper'".to_string()], "{unused:?}");
        let program = analyze("pub fn api() i32 { ret 1; }\nfn main() i32 { ret 0; }\n");
        assert!(
            program.warnings.iter().any(|w| w.message == "unused function 'api'"),
            "{:?}",
            program.warnings
        );
    }

    #[test]
    fn specializations_accept_multi_slot_enum_payloads() {
        // Enum payloads are stored inline with their slot count (D-030
        // stage 2), so a specialization may carry a fixed array.
        let report = analyze(
            "fn wrap[T](x: T) Option[T] { ret Some(x); }\nfn main() i32 { const w = wrap([1, 2, 3]); const s = wrap(5); 0 }\n",
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);
    }

    #[test]
    fn enum_payloads_take_generic_constructors_from_the_field_type() {
        let report = analyze(
            r#"
enum E { A(Array[i64]), B }
fn main() i32 {
    const e = E.A(Array.new());
    const d: Option[Array[i64]] = Option.Some(Array.new());
    0
}
"#,
        );
        assert!(
            !report.errors.iter().any(|e| e.message.contains("payload: expected")),
            "{:?}",
            report.errors
        );
        let wrong = analyze("enum E { A(bool), B }\nfn main() i32 { const e = E.A(5); 0 }\n");
        assert!(
            wrong.errors.iter().any(|e| e.code == "S08" || e.code == "S01"),
            "{:?}",
            wrong.errors
        );
    }

    #[test]
    fn by_value_trait_object_calls_move_the_object() {
        let report = analyze(
            r#"
struct Res { id: i64, }
trait Show { fn eat(self: Self) i64; fn show(self: &Self) i64; }
impl Show for Res { fn eat(self: Res) i64 { ret self.id; } fn show(self: &Res) i64 { ret self.id; } }
fn main() i64 {
    const d: dyn Show = Res { id: 7 };
    const a = d.eat();
    ret a + d.show();
}
"#,
        );
        assert!(
            report.errors.iter().any(|e| e.code == "S10" && e.message.contains("use of moved value 'd'")),
            "{:?}",
            report.errors
        );
    }

    #[test]
    fn trait_objects_do_not_convert_back_to_concrete_types() {
        let report = analyze(
            r#"
struct Res { id: i64, }
trait Show { fn show(self: &Self) i64; }
impl Show for Res { fn show(self: &Res) i64 { ret self.id; } }
fn take(r: Res) i64 { ret r.id; }
fn main() i64 {
    const d: dyn Show = Res { id: 7 };
    ret take(d);
}
"#,
        );
        assert!(
            report.errors.iter().any(|e| e.code == "S01"
                && e.message.contains("a trait object cannot be used as its concrete type")),
            "{:?}",
            report.errors
        );
    }

    #[test]
    fn moves_in_branches_ending_with_continue_do_not_reach_later_code() {
        let report = analyze(
            r#"
struct Res { id: i32, }
impl Res { fn free(self: Res) void {} }
fn take(r: Res) i32 { ret r.id; }
fn main() void {
    var i: i32 = 0;
    for (i < 3) {
        i = i + 1;
        const r = Res { id: i };
        if (i == 2) { take(r); continue; }
        take(r);
    }
}
"#,
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);
    }

    #[test]
    fn lexical_reference_loans_end_with_their_scope() {
        for source in [
            r#"
fn main() void {
    var value: i32 = 1;
    if true {
        var exclusive: &i32! = &value!;
        *exclusive = 2;
    }
    value = 3;
}
"#,
            r#"
fn main() void {
    var value: i32 = 1;
    if true {
        var shared: &i32 = &value;
        var observed: i32 = *shared;
    }
    value = 3;
}
"#,
        ] {
            let report = analyze(source);
            assert!(
                report.errors.is_empty(),
                "a loan outlived its lexical scope: {source}\n{:?}",
                report.errors
            );
        }
    }

    #[test]
    fn direct_calls_end_temporary_reference_loans() {
        let report = analyze(
            r#"
fn update(value: &i32!) void {
    *value = 2;
}

fn inspect(value: &i32) void {}

fn main() void {
    var value: i32 = 1;
    update(&value!);
    inspect(&value);
    value = 3;
}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "temporary direct-call loans survived the call: {:?}",
            report.errors
        );
    }

    #[test]
    fn reference_variables_may_be_rebound() {
        // Plan item 37: `a = &x` replaces what `a` borrows; inside a branch
        // or a loop the new loan lasts as long as `a`.
        for body in [
            "var x: i32 = 5; const z: i32 = 1; var a: &i32 = &z; const v = *a; a = &x; const w = *a; x = 7;",
            "var x: i32 = 5; var y: i32 = 8; var a: &i32 = &x; a = &y; x = 6; const v = *a;",
            "const x: i32 = 5; const y: i32 = 8; var a: &i32 = &x; var i: i32 = 0; for i < 3 { const v = *a; if i == 0 { a = &y; } else { a = &x; } i += 1; }",
            "var x: i32 = 5; var y: i32 = 1; var a: &i32! = &y!; *a = 2; a = &x!; *a = 3; y = 9;",
            "const x: i32 = 5; const y: i32 = 7; const b: &i32 = &y; var a: &i32 = &x; a = b; const v = *a;",
            "var x: i32 = 1; var a: &i32! = &x!; *a = 2; a = &x!; *a = 3;",
            "const c: i32 = 2; var b: i32 = 1; var r: &i32 = &b; var i: i32 = 0; for i < 3 { const t: i32 = i; r = &t; const v = *r; r = &c; i += 1; } const w = *r;",
            // Plan C20dn: `*a` is the last use before the pure rebinding
            // `a = &x`, so `x += 1` between them is valid.
            "var x: i32 = 5; const z: i32 = 1; var a: &i32 = &z; var i: i32 = 0; for i < 2 { const v = *a; x += 1; a = &x; i += 1; }",
        ] {
            let report = analyze(&format!("fn main() void {{ {body} }}"));
            assert!(report.errors.is_empty(), "{body}: {:?}", report.errors);
        }
        for (body, message) in [
            ("var x: i32 = 5; const z: i32 = 1; var a: &i32 = &z; a = &x; x = 6; const v = *a;", "borrowed"),
            ("var x: i32 = 5; const z: i32 = 1; var a: &i32 = &z; if x > 0 { a = &x; } x = 6; const v = *a;", "borrowed"),
            ("var x: i32 = 5; const z: i32 = 1; var a: &i32 = &z; var i: i32 = 0; for i < 2 { x += 1; const v = *a; a = &x; i += 1; }", "borrowed"),
            ("const z: i32 = 1; var a: &i32 = &z; if true { const x: i32 = 5; a = &x; } const v = *a;", "unavailable owner"),
            ("var x: i32 = 5; var y: i32 = 1; var a: &i32! = &y!; a = &x!; x = 6; *a = 3;", "borrowed"),
            // Review of item 37: a rebinding on a `break` path holds after
            // the loop; copies of the old value keep its loan.
            ("var x: i32 = 5; const z: i32 = 0; var a: &i32 = &z; var i: i32 = 0; for i < 3 { if i == 1 { a = &x; break; } i += 1; } x = 3; const v = *a;", "borrowed"),
            ("const z: i32 = 0; var a: &i32 = &z; var i: i32 = 0; for i < 3 { const x: i32 = i; if i == 1 { a = &x; break; } i += 1; } const v = *a;", "unavailable owner"),
            ("var x: i32 = 1; const y: i32 = 2; var a: &i32 = &x; const b: &i32 = a; a = &y; x = 5; const v = *b;", "borrowed"),
            // Audit 2026-12-07: a body local reached on the next iteration
            // through an outer rebound reference is dead there, also when
            // the body declares it again.
            ("var b: i32 = 1; var r: &i32 = &b; var i: i32 = 0; for i < 3 { const v = *r; const t: i32 = i; r = &t; i += 1; }", "unavailable owner"),
            ("var b: i32 = 1; var r: &i32 = &b; var i: i32 = 0; for i < 3 { const t: i32 = i; const v = *r; r = &t; i += 1; }", "unavailable owner"),
            ("var b: i32 = 1; var r: &i32 = &b; var i: i32 = 0; for i < 3 { i += 1; if i == 1 { const t: i32 = i; r = &t; continue; } const v = *r; }", "unavailable owner"),
        ] {
            let report = analyze(&format!("fn main() void {{ {body} }}"));
            assert!(
                report.errors.iter().any(|e| e.code == "S10" && e.message.contains(message)),
                "{body}: expected `{message}`, got {:?}",
                report.errors
            );
        }
    }

    #[test]
    fn local_reference_bindings_may_be_returned() {
        // Plan item 40: a local reference derived from parameters may be
        // returned; result retention follows the binding.
        let pick = "fn pick(a: &i32, b: &i32) &i32 { const r: &i32 = a; ret r; } \
            fn pick2(a: &i32, b: &i32, c: bool) &i32 { var r: &i32 = a; if c { r = b; } ret r; }";
        let report = analyze(&format!(
            "{pick} fn main() void {{ const x: i32 = 1; var y: i32 = 2; const r = pick(&x, &y); y = 5; const v = *r; }}"
        ));
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        let report = analyze(&format!(
            "{pick} fn main() void {{ const x: i32 = 1; var y: i32 = 2; const r = pick2(&x, &y, true); y = 5; const v = *r; }}"
        ));
        assert!(
            report.errors.iter().any(|e| e.code == "S10" && e.message.contains("borrowed")),
            "{:?}",
            report.errors
        );
        for source in [
            "fn f(a: &i32) &i32 { const l: i32 = 3; const r: &i32 = &l; ret r; } fn main() void {}",
            "fn f(a: &i32, c: bool) &i32 { const l: i32 = 3; var r: &i32 = a; if c { r = &l; } ret r; } fn main() void {}",
        ] {
            let report = analyze(source);
            assert!(
                report.errors.iter().any(|e| e.code == "S10" && e.message.contains("does not outlive")),
                "{source}: {:?}",
                report.errors
            );
        }
    }

    #[test]
    fn match_statement_arms_may_rebind_references() {
        let prelude = "enum O { S(i32), N }";
        let ok = "const x: i32 = 1; const z: i32 = 2; var a: &i32 = &z; const o = O.S(3); match o { O.S(_): a = &x, O.N: a = &z }; const v = *a;";
        let report = analyze(&format!("{prelude} fn main() void {{ {ok} }}"));
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        let bad = "var x: i32 = 1; const z: i32 = 2; var a: &i32 = &z; const o = O.S(3); match o { O.S(_): a = &x, O.N: a = &z }; x = 5; const v = *a;";
        let report = analyze(&format!("{prelude} fn main() void {{ {bad} }}"));
        assert!(report.errors.iter().any(|e| e.code == "S10" && e.message.contains("borrowed")), "{:?}", report.errors);
        // An assignment arm has type `void` (plan C20bi): the match yields
        // no reference to dereference.
        let value = "const x: i32 = 1; const z: i32 = 2; var a: &i32 = &z; const o = O.S(3); const r = match o { O.S(_): a = &x, O.N: a = &z }; const v = *r;";
        let report = analyze(&format!("{prelude} fn main() void {{ {value} }}"));
        assert!(report.errors.iter().any(|e| e.code == "S11" && e.message.contains("void")), "{:?}", report.errors);
    }

    #[test]
    fn rebound_reference_parameters_cannot_return_locals() {
        for source in [
            "fn f(p: &i32) &i32 { var local: i32 = 3; p = &local; ret p; } fn main() void {}",
            "fn f(p: &i32, q: i32) &i32 { if q > 0 { const l: i32 = q; p = &l; } ret p; } fn main() void {}",
            "fn f[T](p: &T, q: T) &T { p = &q; ret p; } fn main() void {}",
        ] {
            let report = analyze(source);
            assert!(
                report.errors.iter().any(|e| e.code == "S10" && e.message.contains("does not outlive this function")),
                "{source}: {:?}",
                report.errors
            );
        }
        // A `&str` is the view itself: rebinding it to a local's view of
        // static data returns that data, not the local.
        let report = analyze("fn f(p: &str) &str { const local: str = \"a\"; p = &local; ret p; } fn main() void {}");
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        let report = analyze("fn f(p: &i32, q: &i32, c: bool) &i32 { if c { p = q; } ret p; } fn main() void {}");
        assert!(report.errors.is_empty(), "{:?}", report.errors);
    }

    #[test]
    fn references_inside_aggregate_arguments_borrow_through_the_result() {
        // D-038 item 9: a reference result may come out of an aggregate
        // argument built in place; its references keep their roots borrowed.
        let prelude = "struct R { r: &i32 } struct K { v: i32 } \
            impl K { fn pick(self: &K, h: R) &i32 { ret h.r; } } \
            fn take(h: R) &i32 { ret h.r; } fn first(xs: [&i32; 2]) &i32 { ret xs[0]; } \
            fn unwrap(o: Option[&i32], d: &i32) &i32 { ret match o { Some(r): r, None: d }; }";
        for body in [
            "var x: i32 = 5; const y = take(R { r: &x }); const v = *y; x = 6;",
            "var a: i32 = 1; var b: i32 = 2; const f = first([&a, &b]); const v = *f; a = 3;",
        ] {
            let report = analyze(&format!("{prelude} fn main() void {{ {body} }}"));
            assert!(report.errors.is_empty(), "{body}: {:?}", report.errors);
        }
        for body in [
            "var x: i32 = 5; const y = take(R { r: &x }); x = 6; const v = *y;",
            "var a: i32 = 1; var b: i32 = 2; const f = first([&a, &b]); a = 3; const v = *f;",
            "var x: i32 = 5; const z: i32 = 0; const y = unwrap(Some(&x), &z); x = 6; const v = *y;",
            "var x: i32 = 5; const k = K { v: 1 }; const y = k.pick(R { r: &x }); x = 6; const v = *y;",
        ] {
            let report = analyze(&format!("{prelude} fn main() void {{ {body} }}"));
            assert!(
                report.errors.iter().any(|e| e.code == "S10" && e.message.contains("borrowed")),
                "{body}: expected a borrow conflict, got {:?}",
                report.errors
            );
        }
    }

    #[test]
    fn reborrow_loans_end_inside_a_statement_after_the_last_use() {
        // D-038 item 9: a loan whose holders are all dead ends before the
        // operand that runs next, not only after the statement.
        let prelude = "struct P { v: i32 } fn take(p: &P!) i32 { p.v += 1; ret p.v; } \
            fn read(p: &P) i32 { ret p.v; } fn both(a: &P!, b: i32) i32 { a.v += b; ret a.v; }";
        let reborrow = "var x = P { v: 1 }; const p = &x!; const r: &P! = p;";
        for body in [
            "const s = take(r) + take(p);",
            "const s = take(r) * 2 + both(p, 1) + take(p);",
            "const b = take(r) > 0 && take(p) > 0;",
            "var t: i32 = 0; t = take(r) - take(p);",
        ] {
            let report = analyze(&format!("{prelude} fn main() void {{ {reborrow} {body} }}"));
            assert!(report.errors.is_empty(), "{body}: {:?}", report.errors);
        }
        let report = analyze(&format!(
            "{prelude} fn main() void {{ var x = P {{ v: 1 }}; const r = &x; const s = read(r) + take(&x!); }}"
        ));
        assert!(report.errors.is_empty(), "shared: {:?}", report.errors);
        // The holder is still pending or used later: rejected.
        for body in [
            "const s = both(r, take(p));",
            "const s = take(r) + take(p) + take(r);",
            "const s = both(p, 1) + take(r) + take(p);",
            "const s = take(r) + take(p); take(r);",
            "const s = take(p) + r.v;",
            "const s = both(p, take(r));",
            "var i: i32 = 0; for i < 2 { const s = take(r) + take(p); i += 1; }",
        ] {
            let report = analyze(&format!("{prelude} fn main() void {{ {reborrow} {body} }}"));
            assert!(
                report.errors.iter().any(|e| e.code == "S10" && e.message.contains("borrowed")),
                "{body}: expected a borrow conflict, got {:?}",
                report.errors
            );
        }
        // A pending operand borrowed the root in the same statement: the
        // dead holder's loan cannot end with it (review of D-038 item 9).
        let extra = "struct T { a: P, b: P } fn view(a: &P, b: i32) i32 { ret b; } \
            fn two(x: &P!, n: i32) i32 { x.v = 100; ret x.v + n; }";
        for body in [
            "var x = P { v: 1 }; const r: &P = &x; const s = view(&x, read(r) + take(&x!));",
            "var t = T { a: P { v: 1 }, b: P { v: 2 } }; const r: &P! = &t.a!; const s = two(&t.b!, take(r) + take(&t.b!));",
        ] {
            let report = analyze(&format!("{prelude} {extra} fn main() void {{ {body} }}"));
            assert!(
                report.errors.iter().any(|e| e.code == "S10" && e.message.contains("borrowed")),
                "{body}: expected a borrow conflict, got {:?}",
                report.errors
            );
        }
    }

    #[test]
    fn resolved_source_calls_reborrow_reference_capabilities() {
        let report = analyze(
            r#"
fn update(value: &i32!) void { *value = 2; }
fn generic_update[T](value: &T!) void {}

fn main() void {
    var value: i32 = 1;
    var capability: &i32! = &value!;
    update(value = capability);
    *capability = 4;
    generic_update[i32](capability);
    *capability = 5;
}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "resolved source reference parameters must reborrow rather than consume their capability: {:?}",
            report.errors
        );
    }

    #[test]
    fn resolved_source_call_owned_parameters_still_consume() {
        let report = analyze(
            r#"
struct Token { value: i32, }
fn take(value: Token) void {}
fn main() void {
    var token = Token { value: 1 };
    take(token);
    var again = token;
}
"#,
        );
        assert!(
            report.errors.iter().any(|error| {
                error.code == "S10" && error.message.contains("moved value 'token'")
            }),
            "an owned direct-call parameter must remain consuming: {:?}",
            report.errors
        );
    }

    #[test]
    fn explicit_shared_receivers_allow_read_only_methods() {
        let valid = analyze(
            r#"
struct Counter { value: i32, }

impl Counter {
    fn read(self: &Counter) i32 {
        ret self.value;
    }
}

fn main() void {
    var counter = Counter { value: 1 };
    var view = &counter;
    var observed: i32 = counter.read();
    var observed_through_view: i32 = view.read();
}
"#,
        );
        assert!(
            valid.errors.is_empty(),
            "shared receiver rejected a read-only method: {:?}",
            valid.errors
        );

        let invalid = analyze(
            r#"
struct Counter { value: i32, }

impl Counter {
    fn write(self: &Counter) void {
        self.value = 2;
    }
}
"#,
        );
        assert!(
            invalid.errors.iter().any(|error| error.code == "S07"),
            "shared receiver was allowed to mutate: {:?}",
            invalid.errors
        );

        let wrong_receiver = analyze(
            r#"
struct Counter { value: i32, }

impl Counter {
    fn invalid(self: &i32) void {}
}
"#,
        );
        assert!(
            wrong_receiver
                .errors
                .iter()
                .any(|error| error.code == "S14"),
            "implementation accepted a receiver for the wrong type: {:?}",
            wrong_receiver.errors
        );

        let exclusive_receiver = analyze(
            r#"
struct Counter { value: i32, }

impl Counter {
    fn write(self: &Counter!) void {
        self.value = 2;
    }
}

fn main() void {
    var counter = Counter { value: 1 };
    counter.write();
}
"#,
        );
        assert!(
            exclusive_receiver.errors.is_empty(),
            "exclusive receiver could not mutate its owner: {:?}",
            exclusive_receiver.errors
        );

        let non_receiver_reference = analyze(
            r#"
struct Counter { value: i32, }

impl Counter {
    fn inspect(other: &Counter) i32 { ret other.value; }
}

fn main() void {
    var counter = Counter { value: 1 };
    var view = &counter;
    var observed: i32 = view.inspect();
}
"#,
        );
        assert!(
            non_receiver_reference
                .errors
                .iter()
                .any(|error| error.code == "S07"),
            "a non-`self` reference parameter became a shared receiver: {:?}",
            non_receiver_reference.errors
        );

        let receiver_argument_conflict = analyze(
            r#"
struct Counter { value: i32, }

impl Counter {
    fn inspect(self: &Counter, blocked: &Counter!) void {}
}

fn main() void {
    var counter = Counter { value: 1 };
    counter.inspect(&counter!);
}
"#,
        );
        assert!(
            receiver_argument_conflict
                .errors
                .iter()
                .any(|error| error.code == "S10"),
            "exclusive argument overlapped a shared receiver loan: {:?}",
            receiver_argument_conflict.errors
        );

        let exclusive_receiver_conflicts_with_shared_loan = analyze(
            r#"
struct Counter { value: i32, }

impl Counter {
    fn write(self: &Counter!) void { self.value = 2; }
}

fn main() void {
    var counter = Counter { value: 1 };
    var view = &counter;
    counter.write();
    const after: i32 = view.value;
}
"#,
        );
        assert!(
            exclusive_receiver_conflicts_with_shared_loan
                .errors
                .iter()
                .any(|error| error.code == "S10"),
            "exclusive receiver ignored an outstanding shared loan: {:?}",
            exclusive_receiver_conflicts_with_shared_loan.errors
        );

        let exclusive_receiver_rejects_shared_reference = analyze(
            r#"
struct Counter { value: i32, }

impl Counter {
    fn write(self: &Counter!) void { self.value = 2; }
}

fn main() void {
    var counter = Counter { value: 1 };
    var view = &counter;
    view.write();
}
"#,
        );
        assert!(
            exclusive_receiver_rejects_shared_reference
                .errors
                .iter()
                .any(|error| error.code == "S07"),
            "exclusive receiver accepted a shared reference: {:?}",
            exclusive_receiver_rejects_shared_reference.errors
        );

        let exclusive_receiver_rejects_const_owner = analyze(
            r#"
struct Counter { value: i32, }

impl Counter {
    fn write(self: &Counter!) void { self.value = 2; }
}

fn main() void {
    const counter = Counter { value: 1 };
    counter.write();
}
"#,
        );
        assert!(
            exclusive_receiver_rejects_const_owner
                .errors
                .iter()
                .any(|error| error.code == "S07"),
            "exclusive receiver accepted a const owner: {:?}",
            exclusive_receiver_rejects_const_owner.errors
        );

        let exclusive_reference_can_call_exclusive_receiver = analyze(
            r#"
struct Counter { value: i32, }

impl Counter {
    fn write(self: &Counter!) void { self.value = 2; }
}

fn main() void {
    var counter = Counter { value: 1 };
    var exclusive: &Counter! = &counter!;
    exclusive.write();
}
"#,
        );
        assert!(
            exclusive_reference_can_call_exclusive_receiver
                .errors
                .is_empty(),
            "exclusive reference could not call an exclusive receiver: {:?}",
            exclusive_reference_can_call_exclusive_receiver.errors
        );

        let generic_exclusive_receiver = analyze(
            r#"
struct Box[T] { value: T, }

impl Box[T] {
    fn touch(self: &Box[T]!) void {}
}

fn main() void {
    var boxed: Box[i32] = Box { value: 1 };
    boxed.touch();
}
"#,
        );
        assert!(
            generic_exclusive_receiver.errors.is_empty(),
            "generic exclusive receiver did not resolve: {:?}",
            generic_exclusive_receiver.errors
        );
    }

    #[test]
    fn explicit_reference_receivers_preserve_field_types() {
        let report = analyze(
            r#"
struct Handle { padding: i64, value: isize, }

impl Handle {
    fn fd(self: &Handle) i32 { ret self.value as i32; }
    fn reset(self: &Handle!) void { self.value = -1; }
}

fn main() void {
    var handle = Handle { padding: 0, value: 7 };
    var fd: i32 = handle.fd();
    handle.reset();
}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "reference receiver field access lost its type: {:?}",
            report.errors
        );
    }

    #[test]
    fn bare_receivers_consume_whole_owners_but_reference_receivers_do_not() {
        let consumed = analyze(
            r#"
struct Token { value: i32, }
impl Token {
    fn consume(self: Token) i32 { ret self.value; }
    fn observe(self: &Token) i32 { ret self.value; }
}
fn main() void {
    var token = Token { value: 1 };
    var value: i32 = token.consume();
    token.observe();
}
"#,
        );
        assert!(
            consumed
                .errors
                .iter()
                .any(|error| error.code == "S10" && error.message.contains("moved value 'token'")),
            "bare receiver did not consume its owner: {:?}",
            consumed.errors
        );

        let borrowed = analyze(
            r#"
struct Token { value: i32, }
impl Token { fn consume(self: Token) i32 { ret self.value; } }
fn main() void {
    var token = Token { value: 1 };
    var view: &Token = &token;
    token.consume();
    const after: i32 = view.value;
}
"#,
        );
        assert!(
            borrowed.errors.iter().any(|error| {
                error.code == "S10"
                    && error
                        .message
                        .contains("cannot move `token` while it is shared-borrowed")
            }),
            "consuming receiver ignored the active shared loan: {:?}",
            borrowed.errors
        );

        let field = analyze(
            r#"
struct Token { value: i32, }
struct Holder { token: Token, }
impl Token { fn consume(self: Token) i32 { ret self.value; } }
fn main() void {
    var holder = Holder { token: Token { value: 1 } };
    holder.token.consume();
}
"#,
        );
        assert!(
            field.errors.is_empty(),
            "a consuming method on a field is a place-level move: {:?}",
            field.errors
        );
    }

    #[test]
    fn rejects_unsupported_partial_moves_of_owned_places() {
        // A straight-line field move out of a structural local is a
        // place-level move: the local keeps (and later destroys) its other
        // fields, and cannot be used whole afterwards.
        let moved = analyze(
            r#"struct Token { value: i32, } struct Holder { token: Token, other: Token, } fn take(token: Token) void {} fn main() void { var holder = Holder { token: Token { value: 1 }, other: Token { value: 2 } }; take(holder.token); take(holder.other); }"#,
        );
        assert!(moved.errors.is_empty(), "{:?}", moved.errors);
        // D-048: a literal-index element of a local fixed array moves out
        // like a field.
        let element = analyze(
            r#"struct Token { value: i32, } fn take(token: Token) void {} fn main() void { var tokens = [Token { value: 1 }, Token { value: 2 }]; take(tokens[0]); take(tokens[1]); tokens[0] = Token { value: 3 }; take(tokens[0]); }"#,
        );
        assert!(element.errors.is_empty(), "{:?}", element.errors);
        for (source, message) in [
            (r#"struct Token { value: i32, } struct Holder { token: Token, } fn take(token: Token) void {} fn consume(holder: Holder) void {} fn main() void { var holder = Holder { token: Token { value: 1 } }; take(holder.token); consume(holder); }"#, "use of partially moved value 'holder'"),
            (r#"struct Token { value: i32, } struct Holder { token: Token, } fn take(token: Token) void {} fn main() void { var holder = Holder { token: Token { value: 1 } }; take(holder.token); take(holder.token); }"#, "use of moved field `holder.token`"),
            (r#"struct Token { value: i32, } struct Holder { token: Token, } fn take(token: Token) void {} fn main() void { var holder = Holder { token: Token { value: 1 } }; var i: i32 = 0; for (i < 2) { take(holder.token); i = i + 1; } }"#, "cannot move 'holder.token' inside a loop: reinitialize the field before the iteration ends"),
            (r#"struct Token { value: i32, } fn take(token: Token) void {} fn main() void { var tokens = [Token { value: 1 }]; take(tokens[0]); take(tokens[0]); }"#, "use of moved element `tokens[0]`"),
            (r#"struct Token { value: i32, } fn take(token: Token) void {} fn consume(tokens: [Token; 1]) void {} fn main() void { var tokens = [Token { value: 1 }]; take(tokens[0]); consume(tokens); }"#, "use of partially moved value 'tokens' (element `tokens[0]`"),
            (r#"struct Token { value: i32, } fn take(token: Token) void {} fn main() void { var tokens = [Token { value: 1 }]; var i: i32 = 0; for (i < 2) { take(tokens[0]); i = i + 1; } }"#, "cannot move 'tokens[0]' inside a loop: reinitialize the element"),
        ] {
            let report = analyze(source);
            assert!(
                report.errors.iter().any(|error| error.code == "S10" && error.message.contains(message)),
                "{source}: {:?}",
                report.errors
            );
        }
        for source in [
            // D-048: only a literal index moves an element out.
            r#"struct Token { value: i32, } fn take(token: Token) void {} fn main() void { var tokens = [Token { value: 1 }]; var i: usize = 0; take(tokens[i]); }"#,
            r#"struct Token { value: i32, } fn take(token: Token) void {} fn main() void { var token = Token { value: 1 }; var view: &Token = &token; take(*view); }"#,
        ] {
            let report = analyze(source);
            assert!(
                report.errors.iter().any(|error| error.code == "S10"
                    && (error.message.contains("cannot move this element out of a fixed array")
                        || error.message.contains("cannot move a value out of a reference"))),
                "partial move was accepted: {:?}",
                report.errors
            );
        }

        for source in [
            r#"struct Token { value: i32, } struct Holder { token: Token, } fn take(value: i32) void {} fn main() void { var holder = Holder { token: Token { value: 1 } }; take(holder.token.value); }"#,
            r#"struct Holder { value: f16, } fn take(value: f16) void {} fn main() void { var holder = Holder { value: 1.0 as f16 }; take(holder.value); }"#,
            r#"struct Holder[T] { value: T, } fn take[T](holder: Holder[T]) T { ret holder.value; }"#,
        ] {
            let report = analyze(source);
            assert!(
                report.errors.is_empty(),
                "copyable or unconstrained generic projection was rejected: {:?}",
                report.errors
            );
        }
    }

    #[test]
    fn rejects_owned_contiguous_element_reads_until_borrows_exist() {
        let owned = analyze(
            r#"
struct Token { value: i32 }
@intrinsic("quazi.array.load") unsafe fn load[T](base: *u8, index: usize) T;
@contiguous_elements(element=T, pointer=storage, length=count)
struct Buffer[Marker, T] { storage: *u8, count: usize }
impl Buffer[Marker, T] {
    fn free(self: Buffer[Marker, T]) void {}
    fn element(self: &Buffer[Marker, T], index: usize) T { unsafe { ret load(self.storage, index); } }
}
fn inspect(items: Buffer[i32, Token]) void { const token: Token = items.element(0); }
fn main() void {}
"#,
        );
        assert!(
            owned.errors.iter().any(|error| {
                error.code == "S10"
                    && error
                        .message
                        .contains("cannot read an owned contiguous-container element by value")
            }),
            "owned contiguous-element reads must not create a shallow second owner: {:?}",
            owned.errors
        );

        let plain = analyze(
            r#"
@intrinsic("quazi.array.load") unsafe fn load[T](base: *u8, index: usize) T;
@contiguous_elements(element=T, pointer=storage, length=count)
struct Buffer[Marker, T] { storage: *u8, count: usize }
impl Buffer[Marker, T] {
    fn free(self: Buffer[Marker, T]) void {}
    fn element(self: &Buffer[Marker, T], index: usize) T { unsafe { ret load(self.storage, index); } }
}
fn inspect(items: Buffer[i32, i32]) void { const value: i32 = items.element(0); }
fn main() void {}
"#,
        );
        assert!(
            plain.errors.is_empty(),
            "Plain Array.get should remain usable: {:?}",
            plain.errors
        );
    }

    #[test]
    fn rejects_owned_contiguous_index_reads_until_borrows_exist() {
        let source = r#"
struct Token { value: i32 }
trait Index[I, T] { fn index(self: &Self, index: I) T; }
@intrinsic("quazi.array.load") unsafe fn load[T](base: *u8, index: usize) T;
@contiguous_elements(element=T, pointer=storage, length=count)
struct Buffer[Marker, T] { storage: *u8, count: usize }
impl Buffer[Marker, T] {
    fn free(self: Buffer[Marker, T]) void {}
    @contiguous_element_replace fn set(self: &Buffer[Marker, T]!, index: usize, value: T) void {}
    @contiguous_element_remove fn remove(self: &Buffer[Marker, T]!, index: usize) T { unsafe { ret load(self.storage, index); } }
}
impl Index[usize, T] for Buffer[Marker, T] {
    fn index(self: &Buffer[Marker, T], index: usize) T { unsafe { ret load(self.storage, index); } }
}
struct Holder { items: Buffer[i32, Token] }
fn inspect(items: Buffer[i32, Token]) void { const token: Token = items[0]; }
fn observe(items: Buffer[i32, Token]) void { items[0].value; }
type OwnedBuffer = Buffer[i32, Token];
fn borrowed(items: &Buffer[i32, Token]) void { items[0]; }
fn alias(items: OwnedBuffer) void { items[0]; }
fn method_borrowed(items: &Buffer[i32, Token]) void { const token: Token = items.index(0); }
fn projected(holder: Holder) void { const token: Token = holder.items[0]; }
fn plain(items: Buffer[i32, i32]) void { const value: i32 = items[0]; }
fn replace(items: Buffer[i32, Token], value: Token) void { items[0] = value; }
fn remove(items: Buffer[i32, Token]) Token { ret items.remove(0); }
fn main() void {}
"#;
        let report = analyze(source);
        let reads: Vec<_> = report
            .errors
            .iter()
            .filter(|error| {
                error.code == "S10"
                    && error
                        .message
                        .contains("cannot read an owned contiguous-container element by value")
            })
            .collect();
        assert_eq!(
            reads.len(),
            6,
            "indexing must not duplicate an owned element, even for observation or projected roots: {:?}",
            report.errors
        );
        // `items[0] = value` of a user container is S07: indexed assignment
        // lowers only for fixed arrays, slices and `Array` (plan C20fk).
        let assignments = report
            .errors
            .iter()
            .filter(|error| error.code == "S07" && error.message.contains("cannot assign to an element of `Buffer`"))
            .count();
        assert_eq!(assignments, 1, "{:?}", report.errors);
        assert_eq!(
            report.errors.len(),
            7,
            "Plain indexing should remain usable: {:?}",
            report.errors
        );

        let exclusive = analyze(&source.replace(
            "fn index(self: &Buffer[Marker, T],",
            "fn index(self: &Buffer[Marker, T]!,",
        ));
        assert!(
            exclusive
                .errors
                .iter()
                .filter(|error| error.code == "S10"
                    && error
                        .message
                        .contains("cannot read an owned contiguous-container element by value"))
                .count()
                >= 5,
            "exclusive Index must not bypass the owned read gate: {:?}",
            exclusive.errors
        );

        let replacement = analyze(
            r#"
struct Token { value: i32 }
trait Index[I, T] { fn index(self: &Self, index: I) T; }
@intrinsic("quazi.array.load") unsafe fn load[T](base: *u8, index: usize) T;
@contiguous_elements(element=T, pointer=ptr, length=len)
struct Array[T] { ptr: *u8, len: usize }
impl Array[T] {
    fn free(self: Array[T]) void {}
    fn get(self: &Array[T], index: usize) T { unsafe { ret load(self.ptr, index); } }
    @contiguous_element_replace fn set(self: &Array[T]!, index: usize, value: T) void {}
}
impl Index[usize, T] for Array[T] {
    fn index(self: &Array[T], index: usize) T { ret self.get(index); }
}
fn replace(items: Array[Token], value: Token) void { items[0] = value; }
"#,
        );
        assert!(
            replacement.errors.is_empty(),
            "owning indexed replacement must remain legal: {:?}",
            replacement.errors
        );
    }

    #[test]
    fn rejects_generic_owned_contiguous_reads_at_concrete_specializations() {
        let definitions = r#"
struct Token { value: i32 }
trait Index[I, T] { fn index(self: &Self, index: I) T; }
@intrinsic("quazi.array.load") unsafe fn load[T](base: *u8, index: usize) T;
@contiguous_elements(element=T, pointer=storage, length=count)
struct Buffer[Marker, T] { storage: *u8, count: usize }
impl Buffer[Marker, T] {
    fn free(self: Buffer[Marker, T]) void {}
    fn element(self: &Buffer[Marker, T], index: usize) T { unsafe { ret load(self.storage, index); } }
}
impl Index[usize, T] for Buffer[Marker, T] {
    fn index(self: &Buffer[Marker, T], index: usize) T { ret self.element(index); }
}
fn indexed[T](items: Buffer[i32, T]) T { ret items[0]; }
fn method[T](items: Buffer[i32, T]) T { ret items.element(0); }
fn forward[U](items: Buffer[i32, U]) U { ret indexed[U](items); }
"#;
        for operation in ["indexed", "method", "forward"] {
            let report = analyze(&format!(
                "{definitions} fn entry(items: Buffer[i32, Token]) Token {{ ret {operation}[Token](items); }}"
            ));
            assert!(
                report.errors.iter().any(|error| error.code == "S10"
                    && error.message.contains("specialization")
                    && error
                        .message
                        .contains("cannot read an owned contiguous-container element by value")),
                "generic {operation} bypassed ownership checking: {:?}",
                report.errors
            );
            let plain = analyze(&format!(
                "{definitions} fn entry(items: Buffer[i32, i32]) i32 {{ ret {operation}[i32](items); }}"
            ));
            assert!(
                plain.errors.is_empty(),
                "plain generic {operation} was rejected: {:?}",
                plain.errors
            );
        }

        let shadowed = analyze(&format!(
            r#"{definitions}
type T = Token;
fn entry(items: Buffer[i32, T]) T {{ ret indexed[T](items); }}
"#
        ));
        assert!(
            shadowed
                .errors
                .iter()
                .any(|error| error.code == "S10" && error.message.contains("specialization")),
            "a same-named global alias must not hide the concrete owner: {:?}",
            shadowed.errors
        );
        let impl_source = format!(
            r#"{definitions}
struct Wrapper[A] {{ items: Buffer[i32, A] }}
impl Wrapper[B] {{ fn read(self: Wrapper[B]) B {{ ret self.items[0]; }} }}
fn entry(wrapper: Wrapper[Token]) Token {{ ret wrapper.read(); }}
"#
        );
        let owning_impl = analyze(&impl_source);
        assert!(
            owning_impl
                .errors
                .iter()
                .any(|error| error.code == "S10" && error.message.contains("specialization")),
            "renamed impl binders must retain the concrete ownership check: {:?}",
            owning_impl.errors
        );
        let plain_impl =
            analyze(&impl_source.replace("Wrapper[Token]) Token", "Wrapper[i32]) i32"));
        assert!(
            plain_impl.errors.is_empty(),
            "plain impl indexing was rejected: {:?}",
            plain_impl.errors
        );
        let symbolic = analyze(definitions);
        assert!(
            symbolic.errors.is_empty(),
            "uninstantiated templates must remain usable: {:?}",
            symbolic.errors
        );
        let mut analyzer = Analyzer::new();
        let owned_program = parse_program(&impl_source);
        assert!(
            analyzer
                .analyze_program(&owned_program)
                .errors
                .iter()
                .any(|error| error.code == "S10")
        );
        assert!(
            analyzer
                .analyze_program(&parse_program("fn main() void {}"))
                .errors
                .is_empty(),
            "deferred reads must reset between analyses"
        );

        let hidden = analyze(&(definitions.split("fn indexed[T]").next().unwrap().replace("impl Index[usize, T] for Buffer[Marker, T]", "impl Index[usize, i32] for Buffer[Marker, T]").replace("fn index(self: &Buffer[Marker, T], index: usize) T { ret self.element(index); }", "fn index(self: &Buffer[Marker, T], index: usize) i32 { self.element(index); ret 1; }") + "fn entry(items: Buffer[i32, Token]) i32 { ret items[0]; }"));
        assert!(
            hidden
                .errors
                .iter()
                .any(|error| error.code == "S10" && error.message.contains("specialization")),
            "plain Index results must not hide owning reads in their concrete body: {:?}",
            hidden.errors
        );
    }

    #[test]
    fn rejects_capturing_partially_moved_values() {
        let report = analyze(
            r#"struct Item { value: i32 } struct Pair { a: Item, b: Item } impl Item { fn free(self: Item) void {} } fn peek() i32 { const p = Pair { a: Item { value: 1 }, b: Item { value: 2 } }; const a: Item = p.a; const f: fn() i32 = || p.b.value; ret f(); }"#,
        );
        assert!(
            report.errors.iter().any(|error| error.code == "S10"
                && error.message.contains("cannot capture partially moved value 'p'")),
            "{:?}",
            report.errors
        );
    }

    #[test]
    fn allows_only_structural_receiver_field_returns() {
        let accepted = analyze(
            r#"
struct Item { value: i32 }
struct Outer { item: Item, other: Item }
impl Item { fn free(self: Item) void {} }
impl Outer { fn take(self: Outer) Item { ret self.item; } }
"#,
        );
        assert!(
            accepted.errors.is_empty(),
            "direct receiver-field return should use structural cleanup: {:?}",
            accepted.errors
        );

        // Moving a receiver field into a local is a place-level move.
        let saved = analyze(
            r#"struct Item { value: i32 } struct Outer { item: Item } impl Item { fn free(self: Item) void {} } impl Outer { fn take(self: Outer) Item { const saved = self.item; ret saved; } }"#,
        );
        assert!(saved.errors.is_empty(), "{:?}", saved.errors);
        // A nested receiver field moves out through the drop-guard mask.
        let nested = analyze(
            r#"struct Item { value: i32 } struct Inner { item: Item } struct Outer { inner: Inner } impl Item { fn free(self: Item) void {} } impl Outer { fn take(self: Outer) Item { ret self.inner.item; } }"#,
        );
        assert!(nested.errors.is_empty(), "{:?}", nested.errors);
        // D-028: the type's own by-value receiver may move fields out even
        // when the type has a `free` hook (the hook is then skipped).
        let hooked = analyze(
            r#"struct Item { value: i32 } struct Outer { item: Item, other: Item } impl Item { fn free(self: Item) void {} } impl Outer { fn free(self: Outer) void {} fn take(self: Outer) Item { ret self.item; } fn keep(self: Outer, flag: bool) i32 { if flag { const item: Item = self.other; ret item.value; } ret 0; } }"#,
        );
        assert!(hooked.errors.is_empty(), "{:?}", hooked.errors);
        // Any other owner of a hooked type is still destroyed whole.
        for source in [
            r#"struct Item { value: i32 } struct Outer { item: Item } impl Item { fn free(self: Item) void {} } impl Outer { fn free(self: Outer) void {} } fn take(outer: Outer) Item { ret outer.item; }"#,
            r#"struct Item { value: i32 } struct Outer { item: Item } impl Item { fn free(self: Item) void {} } impl Outer { fn free(self: Outer) void {} fn take(self: Outer) Item { const copy: Outer = self; ret copy.item; } }"#,
        ] {
            let report = analyze(source);
            assert!(
                report.errors.iter().any(|error| {
                    error.code == "S10"
                        && (error.message.contains("cannot move this field out")
                            || error.message.contains("a field moves out of a local struct only"))
                }),
                "unsupported receiver projection was accepted: {source}\n{:?}",
                report.errors
            );
        }
    }

    #[test]
    fn references_are_directional_and_pointee_invariant() {
        for source in [
            "fn main() void { var from_value: &i32 = 42; }",
            "fn main() void { var value: i32 = 1; var wrong_width: &u64 = &value; }",
            "fn take(value: &i32) void {} fn main() void { take(42); }",
            "fn main() void { var value: i32 = 1; var reference: &i32 = &value; var changed: &u64 = reference as &u64; }",
        ] {
            let report = analyze(source);
            assert!(
                report
                    .errors
                    .iter()
                    .any(|error| matches!(error.code, "S01" | "S06" | "S08")),
                "invalid reference conversion was accepted: {source}\n{:?}",
                report.errors
            );
        }

        let valid = analyze(
            r#"
fn inspect(value: &i32) i32 { ret value; }
unsafe fn inspect_raw(value: *i32) i32 { ret *value; }
fn main() void {
    var value: i32 = 7;
    var reference: &i32 = &value;
    var copy: i32 = reference;
    var nested: i32 = inspect(&value);
    var raw_copy: i32 = 0;
    unsafe { raw_copy = inspect_raw(&value); }
}
"#,
        );
        assert!(
            valid.errors.is_empty(),
            "valid lexical references failed: {:?}",
            valid.errors
        );
    }

    #[test]
    fn references_to_fields_and_from_reference_parameters() {
        let valid = analyze(
            r#"
struct Inner { value: i32 }
struct Point { inner: Inner, y: i32 }
impl Point {
    fn inner_ref(self: &Point) &Inner { ret &self.inner; }
    fn me(self: &Point) &Point { ret self; }
}
fn larger(a: &Inner, b: &Inner) &Inner {
    if a.value >= b.value { ret a; }
    ret b;
}
fn main() i32 {
    var point = Point { inner: Inner { value: 1 }, y: 2 };
    const y: &i32 = &point.y;
    const inner = point.inner_ref();
    const other = Inner { value: 5 };
    const best = larger(inner, &other);
    ret *y + best.value + point.me().y;
}
"#,
        );
        assert!(valid.errors.is_empty(), "{:?}", valid.errors);
        for (source, message) in [
            (
                "struct P { y: i32 } fn f(p: P) &i32 { ret &p.y; } fn main() void {}",
                "a returned reference must be a reference parameter",
            ),
            (
                "struct P { y: i32 } impl P { fn y_ref(self: &P) &i32 { ret &self.y; } } fn main() i32 { var p = P { y: 1 }; const r = p.y_ref(); p.y = 2; ret *r; }",
                "cannot mutate `p` while it is shared-borrowed",
            ),
        ] {
            let report = analyze(source);
            assert!(
                report.errors.iter().any(|error| error.message.contains(message)),
                "{source}: {:?}",
                report.errors
            );
        }
    }

    #[test]
    fn closures_in_variadic_slices_are_called_in_place() {
        // A variadic tail of closures: calling an element is fine, moving
        // one out is not (plan item 49).
        let ok = analyze("fn sum(...fs: fn() i32) i32 { var t: i32 = 0; for i: 0..fs.len() { t += (fs[i])(); } ret t; }\nfn main() i32 { const k: i32 = 2; ret sum(|| 1, || k); }\n");
        assert!(ok.errors.is_empty(), "{:?}", ok.errors);
        let moved = analyze("fn keep(...fs: fn() i32) fn() i32 { ret fs[0]; }\nfn main() void {}\n");
        assert!(moved.errors.iter().any(|error| error.code == "S10"), "{:?}", moved.errors);
    }

    #[test]
    fn forwarded_variadics_must_be_the_whole_tail() {
        // `g(x, ...xs)` failed in code generation; forwarding the whole
        // tail works.
        let ok = analyze("fn g(...xs: i32) usize { ret xs.len(); }\nfn f(...xs: i32) usize { ret g(...xs); }\nfn main() void {}\n");
        assert!(ok.errors.is_empty(), "{:?}", ok.errors);
        let mixed = analyze("fn g(...xs: i32) usize { ret xs.len(); }\nfn f(...xs: i32) usize { ret g(1, ...xs); }\nfn main() void {}\n");
        assert!(mixed.errors.iter().any(|error| error.code == "S08" && error.message.contains("whole variadic tail")), "{:?}", mixed.errors);
    }

    #[test]
    fn range_slicing_of_non_local_fixed_arrays_is_a_semantic_error() {
        // Plan item 25: slicing must never reach code generation unresolved.
        // D-043 slices local fixed arrays and `[T]` through the prelude
        // `__slice_copy` (scripts/check_array_slicing.py); an array in a
        // field may be packed, so slicing it is S04.
        let report = analyze(
            "struct S { arr: [i32; 3] }\nfn main() void { const s = S { arr: [1, 2, 3] }; const t = s.arr[0:2]; }",
        );
        assert!(
            report.errors.iter().any(|error| error.code == "S04" && error.message.contains("only a local fixed-size array")),
            "{:?}",
            report.errors
        );
    }

    #[test]
    fn functions_may_return_fn_types_with_references() {
        // Plan item 48: references in a returned `fn` signature belong to each
        // call; the value's own borrows are its captures.
        let report = analyze("fn pick() fn(&i32) &i32 { ret |a| a; } fn main() void {}");
        assert!(report.errors.is_empty(), "{:?}", report.errors);
    }

    #[test]
    fn exclusive_methods_need_an_exclusive_root_through_references() {
        // C8 (2026-12-13, soundness): `r.w.set(..)` through `r: &O` wrote
        // into a value the caller only lent.
        let header = "struct W { n: i32 } impl W { fn set(self: &W!, v: i32) void { self.n = v; } } struct O { w: W }";
        for body in [
            "fn f(r: &O) void { r.w.set(9); }",
            "fn f(a: &[W; 2]) void { a[0].set(9); }",
            "fn f() void { var o = O { w: W { n: 1 } }; const r = &o; r.w.set(1); }",
        ] {
            let report = analyze(&format!("{header} {body} fn main() void {{}}"));
            assert!(
                report.errors.iter().any(|error| error.code == "S07"
                    && error.message.contains("is a shared reference; take `&value!`")),
                "`{body}` was accepted or misreported: {:?}",
                report.errors
            );
        }
        // Through an exclusive reference, even a `const` binding of it.
        let report = analyze(&format!(
            "{header} fn f(r: &O!) void {{ r.w.set(9); }} fn main() void {{ var o = O {{ w: W {{ n: 1 }} }}; const r = &o!; r.w.set(1); f(&o!); }}"
        ));
        assert!(report.errors.is_empty(), "{:?}", report.errors);
    }

    #[test]
    fn address_of_each_rejected_form_gets_its_hint() {
        // C4: indexes of an `Array`, dereferences, calls and temporaries are
        // permanent S14 rules; each message names the form to use instead.
        let cases = [
            ("var a: Array[i32] = Array.new(); a.push(1); const r = &a[0];", "a.get_ref(i)"),
            ("var x: i32 = 1; const p = &x; const r = &*p;", "instead of `&*p`"),
            ("const r = &one();", "bind a call result or temporary to a local first"),
            ("var x: i32 = 1; const r = &(x + 1);", "bind a call result or temporary to a local first"),
        ];
        for (body, hint) in cases {
            let source = format!("fn one() i32 {{ 1 }} fn main() void {{ {body} }}");
            let report = analyze(&source);
            assert!(
                report.errors.iter().any(|error| error.code == "S14" && error.message.contains(hint)),
                "`{body}` lacks the hint `{hint}`: {:?}",
                report.errors
            );
        }
    }

    #[test]
    fn address_of_rejects_non_place_expressions() {
        for expression in ["&42", "&(value + 1)", "&Point.missing"] {
            let source = format!(
                "struct Point {{ value: i32, }} fn main() void {{ var value: i32 = 1; var point = Point {{ value: 1 }}; var values = [1, 2]; var invalid = {expression}; }}"
            );
            let report = analyze(&source);
            assert!(
                report.errors.iter().any(|error| {
                    error.code == "S14" && error.message.contains("address-of requires")
                }),
                "non-place `{expression}` was accepted: {:?}",
                report.errors
            );
        }

        // An element of a fixed array is a place (plan item 53).
        let element = analyze("fn shared() void { var values = [1, 2]; var first = &values[0]; } fn exclusive() void { var values = [1, 2]; var second = &values[1]!; *second = 3; } fn main() void {}");
        assert!(element.errors.is_empty(), "fixed-array element should be addressable: {:?}", element.errors);

        // `&a[i]!` needs a mutable array, and not one behind `&[T; N]`.
        for source in [
            "fn f(a: &[i32; 2]) void { const r = &a[0]!; } fn main() void {}",
            "fn main() void { const a: [i32; 2] = [1, 2]; const r = &a[0]!; }",
        ] {
            let report = analyze(source);
            assert!(report.errors.iter().any(|error| error.code == "S07"), "{source}: {:?}", report.errors);
        }

        // An `Array` element is borrowed with `get_ref` (its `[]` is a value).
        let contiguous = analyze("fn main() void { var values: Array[i32] = Array.new(); values.push(1); var first = &values[0]; }");
        assert!(
            contiguous.errors.iter().any(|error| error.code == "S14" && error.message.contains("get_ref")),
            "{:?}",
            contiguous.errors
        );

        let grouped = analyze("fn main() void { var value: i32 = 1; var reference = &(value); }");
        assert!(
            grouped.errors.is_empty(),
            "grouped local should remain addressable: {:?}",
            grouped.errors
        );
    }

    #[test]
    fn references_cannot_escape_or_be_invalidated() {
        for source in [
            "fn leak() &i32 { var value: i32 = 1; ret &value; }",
            // D-037 stage 2a: shared `&T` fields are allowed, but they
            // cannot carry a local's reference out of its scope.
            "struct Holder { value: &i32, } fn leak() Holder { var value: i32 = 1; ret Holder { value: &value }; } fn main() void {}",
            "enum Holder { Value(&i32), } fn leak() Holder { var value: i32 = 1; ret Holder.Value(&value); } fn main() void {}",
            "struct Holder { value: &i32!, } fn main() void { var x: i32 = 1; const h = Holder { value: &x! }; const y = x; *h.value = y; }",
            "fn main() void { var value: i32 = 1; var items = [&value]; value = 2; const after: i32 = *items[0]; }",
            "fn main() void { var x: i32 = 1; const r = &x; const rr = &r; x = 2; const after: i32 = **rr; }",
            // Rebinding is allowed (plan item 37); using the new referent's
            // owner while the rebound reference lives is not.
            "fn main() void { var first: i32 = 1; var second: i32 = 2; var reference: &i32 = &first; reference = &second; second = 3; const after: i32 = *reference; }",
            "fn main() void { var value: i32 = 1; var reference: &i32 = &value; var closure: fn() i32 = || *reference; value = 2; const after: i32 = closure(); }",
            "fn main() void { var value: i32 = 1; var reference: &i32 = &value; value = 2; const after: i32 = *reference; }",
        ] {
            let report = analyze(source);
            assert!(
                report
                    .errors
                    .iter()
                    .any(|error| { matches!(error.code, "S07" | "S10") }),
                "escaping or invalidated reference was accepted: {source}\n{:?}",
                report.errors
            );
        }
    }

    #[test]
    fn shared_references_cannot_dispatch_methods() {
        for source in [
            r#"struct Counter { value: i32, } impl Counter { fn bump(self: Counter) Counter { ret Counter { value: self.value + 1 }; } } fn main() void { var owner = Counter { value: 1 }; var reference = &owner; reference.bump(); }"#,
            r#"struct Counter { value: i32, } impl Counter { fn bump(self: Counter) Counter { ret Counter { value: self.value + 1 }; } } fn main() void { var owner = Counter { value: 1 }; var reference = &owner; (*reference).bump(); }"#,
            r#"struct Counter { value: i32, } impl Counter { fn bump(self: Counter) Counter { ret Counter { value: self.value + 1 }; } } fn use(reference: &Counter) void { reference.bump(); } fn main() void {}"#,
        ] {
            let report = analyze(source);
            assert!(
                report.errors.iter().any(|error| {
                    error.code == "S07" && error.message.contains("through a shared reference")
                }),
                "method dispatch through a shared reference was accepted: {source}\n{:?}",
                report.errors
            );
        }
    }

    #[test]
    fn aggregate_references_cannot_be_materialized_as_mutable_aliases() {
        for operation in ["alias.bump();", "alias.value = 2;"] {
            let source = format!(
                "struct Counter {{ value: i32, }} impl Counter {{ fn bump(self: Counter) Counter {{ ret Counter {{ value: self.value + 1 }}; }} }} fn mutate(reference: &Counter) void {{ var alias: Counter = *reference; {operation} }} fn main() void {{}}"
            );
            let report = analyze(&source);
            assert!(
                report.errors.iter().any(|error| {
                    error.code == "S10" && error.message.contains("cannot copy `Counter` out of a reference")
                }),
                "aggregate reference became a mutable alias via `{operation}`: {:?}",
                report.errors
            );
        }

        // `*r` copies a fixed array of plain words (a block load, checked at
        // run time by check_copy.py); one of owned values stays S10.
        let fixed_array = analyze(
            "fn main() void { var values = [1, 2]; var reference = &values; var alias: [i32; 2] = *reference; }",
        );
        assert!(fixed_array.errors.is_empty(), "{:?}", fixed_array.errors);
        let owned_array = analyze(
            "fn main() void { var values: [String; 1] = [String.from(\"a\")]; var reference = &values; var alias: [String; 1] = *reference; }",
        );
        assert!(
            owned_array.errors.iter().any(|error| {
                error.code == "S10" && error.message.contains("cannot copy `[String; 1]` out of a reference")
            }),
            "an owned array was copied out of a reference: {:?}",
            owned_array.errors
        );
    }

    #[test]
    fn borrowed_enum_matches_bind_plain_payloads_but_not_owned_ones() {
        let tag_only = analyze(
            r#"
enum Maybe { Some(i32), None, }

fn is_some(value: &Maybe) bool {
    ret match value { Some(_): true, None: false, };
}

fn main() void {}
"#,
        );
        assert!(
            tag_only.errors.is_empty(),
            "borrowed enum tag inspection was rejected: {:?}",
            tag_only.errors
        );

        for source in [
            r#"
enum Maybe { Some(i32), None, }

fn read(value: &Maybe) i32 {
    ret match value { Some(payload): payload, None: 0, };
}

fn main() void {}
"#,
            r#"
enum Maybe { Some(i32), None, }

fn is_one(value: &Maybe) bool {
    ret match value { Some(1): true, Some(_): false, None: false, };
}

fn main() void {}
"#,
        ] {
            // A plain `Copy` payload is copied out; the enum stays borrowed.
            let payload_pattern = analyze(source);
            assert!(
                payload_pattern.errors.is_empty(),
                "borrowed enum plain payload pattern was rejected: {:?}",
                payload_pattern.errors
            );
        }
        let owned_payload = analyze(
            r#"
enum Named { Some(String), None, }

fn read(value: &Named) i32 {
    ret match value { Some(text): 1, None: 0, };
}

fn main() void {}
"#,
        );
        assert!(
            owned_payload.errors.iter().any(|error| {
                error.code == "S10" && error.message.contains("can be bound only when it is a plain `Copy` value")
            }),
            "an owned payload was bound through a borrowed enum: {:?}",
            owned_payload.errors
        );

        let scalar_binding = analyze(
            r#"
fn observe(value: &i32) i32 { ret match value { observed: 1, }; }
fn main() void {}
"#,
        );
        assert!(
            scalar_binding.errors.is_empty(),
            "the borrowed-enum restriction affected a scalar match: {:?}",
            scalar_binding.errors
        );
    }

    #[test]
    fn inferred_owner_cannot_move_while_borrowed() {
        let report = analyze(
            "struct Owned { value: i32, } fn consume(value: Owned) void {} fn main() void { var owner = Owned { value: 1 }; var reference = &owner; consume(owner); var copy: i32 = reference; }",
        );
        assert!(
            report.errors.iter().any(|error| {
                error.code == "S10" && error.message.contains("cannot move `owner`")
            }),
            "inferred owned local moved while borrowed: {:?}",
            report.errors
        );
    }

    #[test]
    fn generic_and_compound_expressions_cannot_manufacture_references() {
        let generic = analyze(
            "fn fabricate[T](value: i32) T { ret value; } fn main() void { var bad: &i32 = fabricate[&i32](1); }",
        );
        // The body itself is wrong: an `i32` is not a `T` (2026-12-09; an
        // inferred `T = &i32` fabricated a reference before).
        assert!(
            generic.errors.iter().any(|error| {
                error.code == "S01" && error.message.contains("expected T, got i32")
            }),
            "generic reference fabrication was accepted: {:?}",
            generic.errors
        );
        let inferred = analyze(
            "fn fabricate[T](value: i64, hint: T) T { ret value; } fn back[T](value: T) i32 { ret value; } fn main() void { const y: i32 = 5; const bad = fabricate(12345, &y); }",
        );
        assert!(
            inferred.errors.iter().filter(|error| error.code == "S01").count() >= 2,
            "a concrete value was accepted as a type parameter: {:?}",
            inferred.errors
        );

        let branch_escape = analyze(
            r#"enum Maybe { Left(i32), Right(i32), } fn main() void { var item = Maybe.Left(1); var escaped = match item { Left(value): &value, Right(value): &value, }; }"#,
        );
        assert!(
            branch_escape.errors.iter().any(|error| {
                error.code == "S10" && error.message.contains("own pattern binding")
            }),
            "match-arm reference escaped its binding: {:?}",
            branch_escape.errors
        );
    }

    #[test]
    fn math_absorber_mul_zero_folds_to_zero_in_annotated_tree() {
        let report = analyze(
            r#"
fn mul(x: i32) i32 {
    ret x * 0;
}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "unexpected errors: {:?}",
            report.errors
        );
        // The binary expr annotation must carry const_value = Int(0)
        assert!(
            report
                .annotated_exprs
                .iter()
                .any(|a| a.const_value == Some(ConstValue::Int(0))),
            "x * 0 should fold to Int(0) in annotated tree"
        );
        assert!(
            report
                .optimization_hints
                .math_optimizations
                .iter()
                .any(|m| m.description.contains("x * 0 = 0")),
        );
    }

    #[test]
    fn float_zero_does_not_absorb_an_unknown_ieee_value() {
        let report = analyze(
            r#"
fn scale(x: f64) f64 {
    ret 0.0 * x;
}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "unexpected errors: {:?}",
            report.errors
        );
        assert!(
            report.annotated_exprs.last().unwrap().const_value.is_none(),
            "0.0 * x must preserve NaN, infinity and signed zero"
        );
        assert!(
            report
                .optimization_hints
                .math_optimizations
                .iter()
                .all(|hint| hint.result_value.is_none())
        );
    }

    #[test]
    fn math_identity_add_zero_emits_suggestion() {
        let report = analyze(
            r#"
fn add(x: i32) i32 {
    ret x + 0;
}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "unexpected errors: {:?}",
            report.errors
        );
        assert!(
            report
                .optimization_hints
                .math_optimizations
                .iter()
                .any(|m| m.description.contains("x + 0 = x")),
            "x + 0 should produce identity optimization hint"
        );
    }

    #[test]
    fn lazy_import_broad_import_suggests_narrower_path() {
        let report = analyze(
            r#"
import std;

fn main() void {
    std.io.stdout.println("hello");
}
"#,
        );
        assert!(
            report.lazy_import_hints.iter().any(|h| {
                h.broad_path == "std" && h.accessed_subpaths.iter().any(|p| p == "std.io.stdout")
            }),
            "expected lazy import hint for std -> std.io.stdout, got {:?}",
            report.lazy_import_hints
        );
        assert!(
            report
                .optimization_hints
                .lazy_import_hints
                .iter()
                .any(|h| h.broad_path == "std"),
        );
    }

    #[test]
    fn lazy_import_used_directly_produces_no_hint() {
        // `std.exit` uses the imported module itself; narrowing the import
        // to `std.io.stdout` would break that call.
        let report = analyze(
            r#"
import std;

fn main() void {
    std.io.stdout.println("hello");
    std.exit(0);
}
"#,
        );
        assert!(
            !report.lazy_import_hints.iter().any(|h| h.broad_path == "std"),
            "{:?}",
            report.lazy_import_hints
        );
    }

    #[test]
    fn lazy_import_exact_import_produces_no_hint() {
        let report = analyze(
            r#"
import std.io.stdout;

fn main() void {
    stdout.println("hello");
}
"#,
        );
        // stdout is the leaf symbol — no deeper sub-path accessed, no hint expected
        assert!(
            report.lazy_import_hints.is_empty(),
            "exact import should not produce a lazy import hint"
        );
    }

    #[test]
    fn dead_function_in_call_chain_is_warned() {
        // helper1 is unused (no callers), helper2 is called only by helper1.
        // helper2 should appear in dead_functions because it's only reachable from dead code.
        let report = analyze(
            r#"
fn helper2(x: i32) i32 {
    ret x;
}

fn helper1() void {
    helper2(1);
}

fn main() void {
    ret;
}
"#,
        );
        // helper1: unused function (directly uncalled)
        assert!(
            report
                .warnings
                .iter()
                .any(|w| w.message.contains("unused function 'helper1'")),
            "expected unused function warning for helper1"
        );
        // helper2: dead function (called only from dead code)
        assert!(
            report.dead_functions.contains(&"helper2".to_string()),
            "helper2 should be in dead_functions, got {:?}",
            report.dead_functions
        );
        assert!(
            report
                .warnings
                .iter()
                .any(|w| w.message.contains("dead function 'helper2'")),
            "expected dead function warning for helper2"
        );
        // main is reachable
        assert!(!report.dead_functions.contains(&"main".to_string()));
    }

    #[test]
    fn reachable_functions_not_in_dead_set() {
        let report = analyze(
            r#"
fn helper(x: i32) i32 {
    ret x + 1;
}

fn main() void {
    helper(1);
}
"#,
        );
        assert!(
            report.dead_functions.is_empty(),
            "helper is reachable, should not be dead"
        );
        assert!(
            report.errors.is_empty(),
            "unexpected errors: {:?}",
            report.errors
        );
    }

    #[test]
    fn for_range_bounds_must_be_integers() {
        let report = analyze(
            r#"
fn main() void {
    for var i : "hello"..10 {
        ret;
    }
}
"#,
        );
        assert!(
            report.errors.iter().any(|e| e
                .message
                .contains("for range start must be an integer type")),
            "expected integer type error for str range start, got: {:?}",
            report.errors.iter().map(|e| &e.message).collect::<Vec<_>>()
        );
    }

    #[test]
    fn for_range_loop_var_has_integer_type() {
        let report = analyze(
            r#"
fn main() void {
    for var i : 0..10 {
        var s: str = i;
    }
}
"#,
        );
        assert!(
            report
                .errors
                .iter()
                .any(|e| e.message.contains("type mismatch")),
            "for loop var typed as i32 — assigning to str should error"
        );
    }

    // ── Borrow checker tests ──────────────────────────────────────────────────

    #[test]
    fn use_after_move_is_error() {
        let report = analyze(
            r#"
struct Point { x: i32, y: i32, }

fn consume(p: Point) i32 { ret p.x; }

fn main() void {
    var p: Point;
    consume(p);
    consume(p);
}
"#,
        );
        assert!(
            report
                .errors
                .iter()
                .any(|e| e.code == "S10" && e.message.contains("use of moved value 'p'")),
            "expected use-after-move error, got: {:?}",
            report.errors.iter().map(|e| &e.message).collect::<Vec<_>>()
        );
    }

    #[test]
    fn moves_in_branches_that_leave_the_function_do_not_reach_later_code() {
        let prefix = "struct Point { x: i32, }\nfn consume(p: Point) i32 { ret p.x; }\n@intrinsic(\"quazi.exit\") unsafe fn halt(code: i32) !;\n";
        for body in [
            "if (flag) { consume(p); ret 1; } ret consume(p);",
            "if (flag) { consume(p); halt(1); } ret consume(p);",
            "if (flag) { ret 2; } else if (!flag) { consume(p); ret 1; } ret consume(p);",
        ] {
            let source =
                format!("{prefix}fn run(flag: bool) i32 {{ const p = Point {{ x: 1 }}; {body} }}");
            let report = analyze(&source);
            assert!(
                !report.errors.iter().any(|e| e.message.contains("use of moved value")),
                "{body}: {:?}",
                report.errors
            );
        }
        // Falling through, or leaving only the loop, still rejects the later
        // use (a move of an outer value inside a loop is S10 by itself).
        for body in [
            "if (flag) { consume(p); } ret consume(p);",
            "for (flag) { if (flag) { consume(p); break; } break; } ret consume(p);",
        ] {
            let source =
                format!("{prefix}fn run(flag: bool) i32 {{ const p = Point {{ x: 1 }}; {body} }}");
            let report = analyze(&source);
            assert!(
                report.errors.iter().any(|e| e.code == "S10"
                    && (e.message.contains("use of moved value 'p'")
                        || e.message.contains("cannot move 'p' inside a loop"))),
                "{body}: {:?}",
                report.errors
            );
        }
    }

    #[test]
    fn locals_shadow_the_current_module_namespace() {
        let report = analyze_module_pair(
            "pub struct Cell { v: i32, }\nimpl Cell { pub fn value(self: &Cell) i32 { ret self.v; } }\npub fn read() i32 { const helpers = Cell { v: 4 }; ret helpers.value(); }\n",
            "import helpers;\nfn main() i32 { ret helpers.read(); }",
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);
    }

    #[test]
    fn private_module_functions_call_public_siblings_without_import() {
        let report = analyze_module_pair(
            "pub fn apply(x: i32) i32 { ret x * 2; }\nfn helper(x: i32) i32 { ret apply(x) + 1; }\npub fn run(x: i32) i32 { ret helper(x); }\n",
            "import helpers;\nfn main() i32 { ret helpers.run(3); }",
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        let report = analyze_module_pair(
            "pub fn apply(x: i32) i32 { ret x * 2; }\n",
            "fn main() i32 { ret apply(3); }",
        );
        assert!(!report.errors.is_empty(), "entry code needs an import");
    }

    #[test]
    fn equality_on_struct_and_enum_handles_is_rejected() {
        let report = analyze(
            "enum Kind { A, B, }\nstruct Pair { x: i32, }\nfn same[T](a: T, b: T) bool { ret a == b; }\nfn main() i32 { const k: Kind = Kind.A; const p = Pair { x: 1 }; const q = Pair { x: 1 }; if (k == Kind.A || p != q) { ret 1; } ret 0; }",
        );
        let messages: Vec<_> = report
            .errors
            .iter()
            .filter(|error| error.code == "S06")
            .map(|error| error.message.as_str())
            .collect();
        assert!(messages.iter().any(|m| m.contains("cannot compare Kind values")), "{messages:?}");
        assert!(messages.iter().any(|m| m.contains("cannot compare Pair values")), "{messages:?}");
        // Scalars and generic parameters keep `==`.
        let report = analyze("fn main() i32 { const a: i32 = 1; if (a == 1 && true != false) { ret 0; } ret 1; }");
        assert!(report.errors.is_empty(), "{:?}", report.errors);
    }

    #[test]
    fn integer_literals_above_i64_fold_as_unsigned() {
        let report = analyze(
            "fn main() i32 { const a: u64 = 18446744073709551614 / 2; const b: bool = 9223372036854775808 > 1; const m: i64 = 9223372036854775807; ret 0; }",
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        let folded = |value: i64| {
            report
                .annotated_exprs
                .iter()
                .any(|annotation| annotation.const_value == Some(ConstValue::Int(value)))
        };
        assert!(folded(9223372036854775807), "u64 division folded as signed");
        assert!(
            report
                .annotated_exprs
                .iter()
                .any(|annotation| annotation.const_value == Some(ConstValue::Bool(true))),
            "u64 comparison folded as signed"
        );
        // Constant signed overflow is reported instead of wrapping (checked
        // integer arithmetic), and does not abort the compiler.
        let report = analyze(
            "fn main() i32 { const m: i64 = 9223372036854775807; const c: i64 = m + 1; ret 0; }",
        );
        assert!(
            report.errors.iter().any(|error| error.code == "S06"
                && error.message.contains("will overflow")),
            "{:?}",
            report.errors
        );
    }

    #[test]
    fn numbers_have_no_to_str() {
        // В9В: only `to_string()` turns a number into text.
        let report = analyze("fn main() i32 { const n: i32 = 5; n.to_str(); ret 0; }");
        assert!(
            report.errors.iter().any(|error| error.message.contains("no method `to_str` on type `i32`")),
            "{:?}",
            report.errors
        );
    }

    #[test]
    fn methods_on_void_results_are_reported() {
        let report = analyze("fn nothing() void { } fn main() i32 { nothing().size(); ret 0; }");
        assert!(
            report.errors.iter().any(|error| error.message.contains("no method `size` on type `void`")),
            "{:?}",
            report.errors
        );
    }

    #[test]
    fn module_constants_are_compile_time_values() {
        let report = analyze(
            "fn area() i64 { ret WIDTH * HEIGHT; } const WIDTH: i64 = 40; const HEIGHT: i64 = WIDTH / 2; pub const NAME: str = \"q\"; const ON: bool = WIDTH > 10; fn main() i32 { const shadow: i64 = 1; if ON { ret (area() + shadow) as i32; } ret 0; }",
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        for (source, message) in [
            (
                "fn f() i32 { var n: i32 = 0; unsafe { n = 1; } ret n; } const X: i32 = f(); fn main() i32 { ret X; }",
                "module-level const `X` must be known at compile time, but `unsafe` blocks are not evaluated at compile time",
            ),
            ("const X: u8 = 300; fn main() i32 { ret 0; }", "does not fit in `u8`"),
            ("const X: i32 = true; fn main() i32 { ret X; }", "expected `i32`, found `bool`"),
            ("struct P { x: i32 } const X: P = 1; fn main() i32 { ret 0; }", "must be a number, `bool` or `str`"),
            ("const X: i32 = 2147483647; const Y: i32 = X + 1; fn main() i32 { ret Y; }", "will overflow"),
        ] {
            let report = analyze(source);
            assert!(
                report.errors.iter().any(|error| error.message.contains(message)),
                "{source}: {:?}",
                report.errors
            );
        }
    }

    /// D-031: temporary loans of arguments end after calls whose effects are
    /// fully described, including through statically dispatched methods and
    /// module paths; a returned reference still keeps its source borrowed.
    #[test]
    fn effect_driven_loans_cover_methods() {
        let accepted = analyze(
            "struct Acc { n: i32 } impl Acc { fn add(self: &Acc!, v: i32) void { self.n = self.n + v; } } \
             fn helper(v: &i32!, acc: &Acc!) void { acc.add(*v); *v = *v + 1; } \
             fn main() i32 { var x: i32 = 5; var acc = Acc { n: 0 }; helper(&x!, &acc!); x = x + 10; acc.n = acc.n + 1; ret x; }",
        );
        assert!(accepted.errors.is_empty(), "{:?}", accepted.errors);
        let returned = analyze(
            "struct S { n: i32 } impl S { fn pick(self: &S, v: &i32) &i32 { ret v; } } \
             fn main() i32 { var x: i32 = 5; const s = S { n: 1 }; const r = s.pick(&x); x = 6; ret *r; }",
        );
        assert!(
            returned.errors.iter().any(|error| error.code == "S10" && error.message.contains("cannot mutate `x`")),
            "{:?}",
            returned.errors
        );
    }

    /// Format specs the runtime does not implement are errors, not
    /// silently ignored.
    #[test]
    fn unsupported_format_specs_are_rejected() {
        let prelude = "pub fn println(template: str, ...args: str) void {} ";
        let ok = analyze(&format!(
            "{prelude}fn main() i32 {{ const n: i32 = 255; const f: f64 = 2.5; println(\"{{}} {{n:x}} {{f:.2}} {{:#b}}\", n, n); ret 0; }}"
        ));
        assert!(
            !ok.errors.iter().any(|error| error.message.contains("format spec")),
            "{:?}",
            ok.errors
        );
        for (spec, ty) in [(">5", "i32"), ("e", "f64"), (".12", "f64"), ("x", "f64")] {
            let source = format!(
                "{prelude}fn main() i32 {{ const v: {ty} = 1 as {ty}; println(\"{{v:{spec}}}\"); ret 0; }}"
            );
            let report = analyze(&source);
            assert!(
                report
                    .errors
                    .iter()
                    .any(|error| error.message.contains(&format!("unsupported format spec `{{:{spec}}}`"))),
                "{source}: {:?}",
                report.errors
            );
        }
    }

    /// D-032: module constants evaluate calls of effect-free source
    /// functions; a value that cannot be known is an error naming why.
    #[test]
    fn module_constants_evaluate_pure_calls() {
        let report = analyze(
            "fn fib(n: i32) i32 { if n < 2 { ret n; } ret fib(n - 1) + fib(n - 2); } \
             fn sum(n: i64) i64 { var total: i64 = 0; for i : 0..n { total += i; } ret total; } \
             fn label(flag: bool) str { ret match flag { true: \"on\", false: \"off\" }; } \
             const F: i32 = fib(15); const S: i64 = sum(10) * 2; const L: str = label(F > 600); \
             const LATER: i32 = EARLY + 1; const EARLY: i32 = fib(3); \
             fn main() i32 { ret F; }",
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        let value = |name: &str| {
            report
                .symbol_table
                .entries
                .iter()
                .find(|entry| entry.name == name)
                .and_then(|entry| entry.symbol.const_value.clone())
                .map(|value| value.to_string())
        };
        assert_eq!(value("F").as_deref(), Some("610"));
        assert_eq!(value("S").as_deref(), Some("90"));
        assert_eq!(value("L").as_deref(), Some("\"on\""));
        assert_eq!(value("LATER").as_deref(), Some("3"));
        for (source, message) in [
            (
                "fn big(x: i32) i32 { ret x * 1000000; } const N: i32 = big(5000); fn main() i32 { ret N; }",
                "the program panics here: attempt to multiply with overflow",
            ),
            (
                "fn spin() i32 { var i: i32 = 0; for (true) { i = i + 0; } ret i; } const N: i32 = spin(); fn main() i32 { ret N; }",
                "exceeded its step limit",
            ),
            (
                "fn deep(n: i32) i32 { ret deep(n + 1); } const N: i32 = deep(0); fn main() i32 { ret N; }",
                "exceeded its call depth limit",
            ),
            (
                "fn id(x: i32) i32 { ret x; } const A: i32 = id(B); const B: i32 = id(A); fn main() i32 { ret A; }",
                "constants that depend on each other",
            ),
            (
                "fn zero() i32 { ret 0; } fn div(x: i32) i32 { ret x / zero(); } const N: i32 = div(1); fn main() i32 { ret N; }",
                "attempt to divide by zero",
            ),
        ] {
            let report = analyze(source);
            assert!(
                report.errors.iter().any(|error| error.message.contains(message)),
                "{source}: {:?}",
                report.errors
            );
        }
    }

    /// D-032: a local `const` whose calls can be evaluated is folded; one
    /// that cannot stays a runtime binding without a diagnostic.
    #[test]
    fn local_constants_fold_pure_calls_and_keep_others_at_run_time() {
        let source = "fn twice(x: i32) i32 { ret x * 2; } fn read(x: i32) i32 { var n: i32 = x; unsafe { n = x; } ret n; } \
             fn main() i32 { const a = twice(21); const b = read(1); const c = twice(b); ret a + b + c; }";
        let report = analyze(source);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        let folded_at = |call: &str| {
            let start = source.find(call).expect("call in source");
            report
                .constant_evaluations
                .iter()
                .find(|evaluation| evaluation.span.start == start && evaluation.span.end > start + 1)
                .map(|evaluation| evaluation.value.to_string())
        };
        assert_eq!(folded_at("twice(21)").as_deref(), Some("42"));
        assert_eq!(folded_at("read(1)"), None);
        assert_eq!(folded_at("twice(b)"), None);
    }

    #[test]
    fn trait_bounds_allow_declared_methods_and_check_instantiations() {
        let prefix = "trait Hashed { fn hash_code(self: &Self) u64; } trait Named { fn label(self: &Self) str; } \
            struct P { x: i32 } impl Hashed for P { fn hash_code(self: &P) u64 { ret self.x as u64; } } \
            impl Named for P { fn label(self: &P) str { ret \"p\"; } } ";
        let report = analyze(&format!(
            "{prefix} struct Holder[T: Hashed + Named] {{ item: T }} \
             fn code[T: Hashed + Named](x: &T) u64 {{ const n = x.label(); ret x.hash_code() + n.len() as u64; }} \
             fn main() i32 {{ const p = P {{ x: 1 }}; const h: Holder[P] = Holder {{ item: P {{ x: 2 }} }}; ret (code[P](&p) as i32) + h.item.x; }}"
        ));
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        for (source, message) in [
            (
                "fn code[T: Hashed](x: &T) u64 { ret x.missing(); } fn main() i32 { ret 0; }",
                "no method `missing` on `T`: its bounds (Hashed) do not declare it",
            ),
            (
                "fn code[T](x: &T) u64 { ret x.hash_code(); } fn main() i32 { ret 0; }",
                "add a trait bound such as `T: Trait`",
            ),
            (
                "fn code[T: Hashed](x: &T) u64 { ret x.hash_code(); } fn main() i32 { const b = true; ret code[bool](&b) as i32; }",
                "`bool` does not implement `Hashed`, required by `T` of `code`",
            ),
        ] {
            let report = analyze(&format!("{prefix} {source}"));
            assert!(
                report.errors.iter().any(|error| error.message.contains(message)),
                "{source}: {:?}",
                report.errors
            );
        }
    }

    #[test]
    fn generic_calls_infer_fixed_array_elements_or_reject_unbound_parameters() {
        // `[T; 2]` bound `T` to the whole array, and an unbound parameter ran
        // the unspecialized function (plan C20fl).
        let report = analyze(
            "fn first[T](a: [T; 2]) T { ret a[0]; } fn take[T](a: [&T; 2]) usize { ret 2; } fn g[T](d: &T, e: &T) usize { ret take([d, e]); } fn main() i32 { const x: [i64; 2] = [4, 5]; const n: i64 = first(x); const m: i64 = 1; ret (n + g(&m, &m) as i64) as i32; }",
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        let report = analyze("fn f[T](x: i64) i64 { ret x; } fn main() i32 { ret f(3) as i32; }");
        assert!(
            report.errors.iter().any(|error| error.code == "S08"
                && error.message.contains("cannot infer type argument `T` of `f`")),
            "{:?}",
            report.errors
        );
        let report = analyze("fn f[T](x: i64) i64 { ret x; } fn main() i32 { ret f[u8](3) as i32; }");
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        // A call that is already wrong keeps its one error; a result the
        // S08 leaves untyped adds no mismatch either (C20fl review 1).
        for source in [
            "fn first[T](a: [T; 2]) T { ret a[0]; } fn main() i32 { first(); ret 0; }",
            "fn first[T](a: [T; 2]) T { ret a[0]; } fn main() i32 { first(5); ret 0; }",
            "fn f[T](a: i64, b: T) i64 { ret a; } fn main() i32 { ret f(1, c=2) as i32; }",
            "fn mk[T]() Option[T] { ret None; } fn main() i32 { const o: Option[i64] = mk(); ret 0; }",
        ] {
            let report = analyze(source);
            assert_eq!(report.errors.len(), 1, "{source}: {:?}", report.errors);
        }
        // An argument with no type (`None`) binds nothing.
        let report = analyze(
            "fn f[T](o: Option[T]) i64 { ret 1; } fn main() i32 { ret f(None) as i32; }",
        );
        assert!(
            report.errors.iter().any(|error| error.code == "S08"
                && error.message.contains("cannot infer type argument `T` of `f`")),
            "{:?}",
            report.errors
        );
    }

    #[test]
    fn static_calls_type_arguments_against_bound_parameters_and_keep_explicit_ones() {
        // C20fl review 3: a caller's type named like the callee's parameter
        // is a binding; explicit arguments type the arguments (`None` was an
        // `Option[T]` of the callee's `T`) and win over the declared type.
        for source in [
            "struct T { v: i64, } struct S { n: i64, } impl S { fn take[T](x: T) i64 { ret 7; } } fn main() i32 { ret (S.take(T { v: 1 }) + S.take[T](T { v: 2 })) as i32; }",
            "struct S { n: i64, } impl S { fn show[T](o: Option[T]) i64 { ret 1; } } fn main() i32 { ret (S.show[i64](None) + S.show[i64](Option.Some(5)) + S.show(Some(6))) as i32; }",
            "struct W[T] { v: T, } impl W[T] { fn mk(v: T) W[T] { ret W { v: v }; } fn conv[U](u: U) W[T] { ret W { v: 0 }; } } fn main() i32 { const w: W[i64] = W.conv([1, 2]); const x: W[i64] = W.conv[u8](1); ret 0; }",
        ] {
            let report = analyze(source);
            assert!(report.errors.is_empty(), "{source}: {:?}", report.errors);
        }
        let report = analyze(
            "struct W[T] { v: T, } impl W[T] { fn mk(v: T) W[T] { ret W { v: v }; } } fn main() i32 { const g: W[[i64; 3]] = W.mk[i64](1); ret 0; }",
        );
        assert!(
            report.errors.iter().any(|error| error.message.contains("declared W[[i64; 3]], got W[i64]")),
            "{:?}",
            report.errors
        );
        // The arity error is the call's one error; an error placeholder fails
        // no bound later; two untyped calls are two errors.
        for (source, count) in [
            ("struct S { n: i64, } impl S { fn show[T](o: Option[T]) i64 { ret 1; } } fn main() i32 { ret S.show(None, 5) as i32; }", 1),
            ("trait Key { fn key(self: &Self) i64; } struct Set[K: Key] { n: i64, } impl Set[K] { fn new() Set[K] { ret Set { n: 0 }; } fn len(self: &Set[K]) i64 { ret self.n; } } fn main() i32 { const s = Set.new(); ret s.len() as i32; }", 1),
            ("fn sz[T]() usize { ret 8; } fn cnt[T](o: Option[T]) usize { ret 1; } fn main() i32 { const a = sz(); const b = cnt(None); ret 0; }", 2),
        ] {
            let report = analyze(source);
            assert_eq!(report.errors.len(), count, "{source}: {:?}", report.errors);
        }
        let report = analyze("struct S { n: i64, } impl S { fn show[T](o: Option[T]) i64 { ret 1; } } fn main() i32 { ret S.show(None, 5) as i32; }");
        assert_eq!(report.errors[0].code, "S10", "{:?}", report.errors);
    }

    #[test]
    fn generic_struct_literals_take_type_arguments_from_the_declared_type() {
        let report = analyze(
            "struct Box2[T] { item: T } fn main() i32 { const b: Box2[i64] = Box2 { item: 5 }; const c: Box2[u8] = Box2 { item: 7 }; ret (b.item as i32) + (c.item as i32); }",
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        let report = analyze(
            "struct Box2[T] { item: T } fn main() i32 { const b: Box2[u8] = Box2 { item: 300 }; ret 0; }",
        );
        assert!(
            report.errors.iter().any(|error| error.message.contains("does not fit in `u8`")),
            "{:?}",
            report.errors
        );
    }

    #[test]
    fn nested_variant_pattern_bindings_have_their_payload_type() {
        // `code` was untyped (S14) because only direct payload bindings were typed.
        let report = analyze(
            "enum Status { Code(i32), Signal(i32) } fn code_of(status: Option[Status]) i32 { ret match status { Some(Status.Code(code)): code, _: 0 }; } fn main() i32 { ret code_of(None); }",
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);
    }

    #[test]
    fn unit_variant_constants_keep_their_enum_type() {
        // `const c = C.B;` was untyped: the match skipped exhaustiveness and
        // trapped at run time, and `const d: bool = c;` was accepted.
        let report = analyze(
            "enum C { A, B, R } fn main() i32 { const c = C.B; const d: bool = c; const v = match c { C.A: 1, C.R: 3 }; ret v; }",
        );
        assert!(
            report.errors.iter().any(|error| error.code == "S09" && error.message.contains("missing [C.B]")),
            "{:?}",
            report.errors
        );
        assert!(
            report.errors.iter().any(|error| error.code == "S01" && error.message.contains("declared bool, got C")),
            "{:?}",
            report.errors
        );
        let report = analyze(
            "enum C { A, B } fn main() i32 { const c = C.B; ret match c { C.A: 1, C.B: 2 }; }",
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);
    }

    #[test]
    fn integer_literals_must_fit_their_declared_type() {
        let report = analyze(
            "fn take(x: i8) i8 { ret x; } fn main() i32 { var y: u8 = 300; const z: u8 = -1; const c: i64 = 9223372036854775807 + 1; take(200); const ok: i8 = -128; const top: u64 = 18446744073709551615; const shift: u64 = 1 << 40; const wrap: u8 = 300 as u8; ret 0; }",
        );
        let messages: Vec<_> = report
            .errors
            .iter()
            .filter(|error| error.code == "S06")
            .map(|error| error.message.as_str())
            .collect();
        assert_eq!(messages.len(), 4, "{:?}", report.errors);
        for literal in ["300 does not fit in `u8`", "-1 does not fit in `u8`", "9223372036854775808 does not fit in `i64`", "200 does not fit in `i8`"] {
            assert!(messages.iter().any(|m| m.contains(literal)), "{literal}: {messages:?}");
        }
    }

    #[test]
    fn function_owner_moves_are_affine_through_calls_assignments_and_casts() {
        for source in [
            "fn one() i32 { ret 1; } fn main() void { var first: fn() i32 = one; var second: fn() i32 = first; first(); }",
            "fn consume(callback: fn() i32) void {} fn one() i32 { ret 1; } fn main() void { var callback: fn() i32 = one; consume(callback); callback(); }",
            "fn consume(callback: fn() i32) void {} fn one() i32 { ret 1; } fn main() void { var callback: fn() i32 = one; consume(callback as fn() i32); callback(); }",
        ] {
            let report = analyze(source);
            assert!(
                report.errors.iter().any(|error| {
                    error.code == "S10" && error.message.contains("use of moved value")
                }),
                "function owner remained usable after a move: {source}\n{:?}",
                report.errors
            );
        }
    }

    #[test]
    fn copy_type_not_moved() {
        let report = analyze(
            r#"
fn double(x: i32) i32 { ret x + x; }

fn main() void {
    var x: i32 = 5;
    double(x);
    double(x);
}
"#,
        );
        let borrow_errors: Vec<_> = report.errors.iter().filter(|e| e.code == "S10").collect();
        assert!(
            borrow_errors.is_empty(),
            "i32 is Copy — should not produce S10 errors: {:?}",
            borrow_errors
        );
    }

    #[test]
    fn reassign_clears_moved_state() {
        let report = analyze(
            r#"
struct Box { val: i32, }

fn consume(b: Box) i32 { ret b.val; }

fn make() Box { var b: Box; ret b; }

fn main() void {
    var b: Box;
    consume(b);
    b = make();
    consume(b);
}
"#,
        );
        let borrow_errors: Vec<_> = report.errors.iter().filter(|e| e.code == "S10").collect();
        assert!(
            borrow_errors.is_empty(),
            "reassign should clear moved state: {:?}",
            borrow_errors
        );
    }

    #[test]
    fn loop_initializer_owners_cannot_be_consumed_by_repeated_regions() {
        for statement in [
            "for var item = make(); false; { consume(item); }",
            "for var item = make(); consume(item) > 0; {}",
            "for var item = make(); false; consume(item) {}",
        ] {
            let source = format!(
                "struct Obj {{ value: i32 }} fn make() Obj {{ ret Obj {{ value: 1 }}; }} fn consume(value: Obj) i32 {{ ret value.value; }} fn main() void {{ {statement} }}"
            );
            let report = analyze(&source);
            assert!(
                report
                    .errors
                    .iter()
                    .any(|error| error.code == "S10" && error.message.contains("inside a loop")),
                "repeated initializer consumption accepted: {source}\n{:?}",
                report.errors
            );
        }
    }

    #[test]
    fn loop_initializer_moves_happen_once_at_the_ambient_depth() {
        let prelude = "struct Obj { value: i32 } fn make() Obj { ret Obj { value: 1 }; } fn consume(value: Obj) i32 { ret value.value; } fn forward(value: Obj) Obj { ret value; }";
        for body in [
            "var item = make(); for consume(item); false; {}",
            "var item = make(); for var inner = item; false; {}",
            "for var item = make(); false; item = forward(item) {}",
        ] {
            let report = analyze(&format!("{prelude} fn main() void {{ {body} }}"));
            assert!(
                report.errors.is_empty(),
                "once-only initialization rejected: {body}\n{:?}",
                report.errors
            );
        }
        for body in [
            "var item = make(); for consume(item); false; {} consume(item);",
            "var item = make(); var i: i32 = 0; for i < 2 { for var inner = item; false; {} i += 1; }",
        ] {
            let report = analyze(&format!("{prelude} fn main() void {{ {body} }}"));
            assert!(
                report.errors.iter().any(|error| error.code == "S10"),
                "initializer lost outer move state: {body}\n{:?}",
                report.errors
            );
        }
    }

    #[test]
    fn loop_initializer_scope_releases_loans_and_preserves_outer_bindings() {
        for body in [
            "var item = make(); for var reference = &item; false; {} consume(item);",
            "var item = make(); for var item = make(); false; {} consume(item);",
        ] {
            let source = format!(
                "struct Obj {{ value: i32 }} fn make() Obj {{ ret Obj {{ value: 1 }}; }} fn consume(value: Obj) i32 {{ ret value.value; }} fn main() void {{ {body} }}"
            );
            let report = analyze(&source);
            assert!(
                report.errors.is_empty(),
                "loop initializer leaked its scope: {source}\n{:?}",
                report.errors
            );
        }
    }

    #[test]
    fn move_in_loop_is_error() {
        let report = analyze(
            r#"
struct Obj { id: i32, }

fn consume(o: Obj) void { ret; }

fn main() void {
    var o: Obj;
    var i: i32 = 0;
    for i < 3 {
        consume(o);
        i += 1;
    }
}
"#,
        );
        assert!(
            report
                .errors
                .iter()
                .any(|e| e.code == "S10" && e.message.contains("use of moved value 'o'") && e.message.contains("inside a loop")),
            "expected move-in-loop error, got: {:?}",
            report.errors.iter().map(|e| &e.message).collect::<Vec<_>>()
        );
    }

    #[test]
    fn foreach_over_explicit_named_array_moves_iterable() {
        let report = analyze(
            r#"
struct Array[T] { value: T, }

fn consume(a: Array[i32]) void { ret; }

fn main() void {
    var arr: Array[i32];
    for item : arr {
        var x: i32 = 1;
    }
    consume(arr);
}
"#,
        );
        let borrow_errors: Vec<_> = report.errors.iter().filter(|e| e.code == "S10").collect();
        assert!(
            !borrow_errors.is_empty(),
            "foreach should move explicitly typed Array[i32]: {:?}",
            borrow_errors
        );
    }

    #[test]
    fn generic_receiver_method_checks_substituted_arg_type() {
        let report = analyze(
            r#"
struct Array[T] { value: T, }

impl Array[T] {
    fn push(self: Array[T], val: T) void { ret; }
}

fn main() void {
    var arr: Array[i32];
    arr.push("hello");
}
"#,
        );
        assert!(
            report
                .errors
                .iter()
                .any(|e| e.code == "S08" && e.message.contains("expected i32, got &str")),
            "Array[i32].push(str) should be rejected, got: {:?}",
            report.errors
        );
    }

    #[test]
    fn generic_associated_constructor_uses_binding_context() {
        let report = analyze(
            r#"
struct Bucket[T] { marker: usize, }

impl Bucket[T] {
    fn new() Bucket[T] { ret Bucket { marker: 0 }; }
}

fn main() void {
    var values: Bucket[i32] = Bucket.new();
}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "contextual generic constructor should infer Bucket[i32]: {:?}",
            report.errors
        );
        assert!(
            report
                .monomorphizations
                .iter()
                .any(|mono| mono.mangled_name == "Bucket.new<i32>"),
            "missing contextual constructor specialization: {:?}",
            report.monomorphizations
        );
    }

    #[test]
    fn multi_slot_generic_specializations_are_accepted() {
        let direct = analyze(
            r#"
fn identity[T](value: T) T { ret value; }

fn main() void {
    var pair = [1, 2];
    var copied = identity[[i32; 2]](pair);
}
"#,
        );
        assert!(
            direct.errors.is_empty(),
            "multi-slot generic function specialization should be accepted: {:?}",
            direct.errors
        );

        let variadic = analyze(
            r#"
fn collect[T](...items: T) void { ret; }

fn main() void {
    collect[[i32; 2]]([1, 2]);
    collect[[i32]]();
}
"#,
        );
        // Variadic elements are packed with their slot stride (D-030).
        assert!(variadic.errors.is_empty(), "{:?}", variadic.errors);
    }

    #[test]
    fn multi_slot_enum_payloads_are_accepted() {
        let report = analyze(
            r#"
enum Wrap { Val([i32; 3]), }

fn main() void { ret; }
"#,
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);
    }

    #[test]
    fn multi_slot_struct_fields_are_stored_inline() {
        // A concrete plain struct stores a fixed-array field inline (offsets
        // count slots); a generic struct instantiated with a multi-slot
        // field type is still rejected.
        let report = analyze(
            r#"
struct Inline { head: i64, data: [i32; 3], tail: i64, }
struct Wrap[T] { value: T, }
fn main() void { var w = Wrap { value: [1, 2] }; ret; }
"#,
        );
        assert_eq!(
            report.struct_field_offsets.get("Inline"),
            Some(&vec![("head".to_string(), 0), ("data".to_string(), 8), ("tail".to_string(), 32)])
        );
        assert_eq!(report.struct_sizes.get("Inline"), Some(&40));
        // Generic instantiations with multi-slot fields are laid out per
        // instantiation too.
        assert!(report.errors.is_empty(), "{:?}", report.errors);
    }

    #[test]
    fn repr_c_aggregate_fields_keep_their_real_layout() {
        let report = analyze(
            r#"
@repr(C)
struct Vec3 { data: [i32; 3], }

fn main() void {
    var v = Vec3 { data: [1, 2, 3] };
}
"#,
        );
        assert!(
            !report.errors.iter().any(|error| {
                error.code == "S14" && error.message.contains("one-slot aggregate representation")
            }),
            "@repr(C) array fields must keep their real layout: {:?}",
            report.errors
        );
    }

    #[test]
    fn nested_fixed_array_literals_are_accepted() {
        let report = analyze(
            r#"
fn main() void {
    var matrix = [[1, 2], [3, 4]];
}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "nested fixed-array literal should be accepted: {:?}",
            report.errors
        );
    }

    #[test]
    fn multi_slot_option_payloads_are_accepted() {
        for source in [
            "fn main() void { var value: Option[[i32; 3]] = Some([1, 2, 3]); }",
            "fn main() void { var value = Some([1, 2, 3]); }",
        ] {
            let report = analyze(source);
            assert!(report.errors.is_empty(), "{source}: {:?}", report.errors);
        }
    }

    #[test]
    fn qualified_enum_constructors_are_validated_in_analysis() {
        let unknown_variant = analyze(
            r#"
fn main() void {
    var value = Option.Nope(5);
}
"#,
        );
        assert!(
            unknown_variant.errors.iter().any(|error| {
                error.code == "S04"
                    && error
                        .message
                        .contains("has no variant or associated function `Nope`")
            }),
            "unknown qualified variant must fail in analysis, not codegen: {:?}",
            unknown_variant.errors
        );

        let arity = analyze(
            r#"
fn main() void {
    var value = Option.Some(1, 2);
}
"#,
        );
        assert!(
            arity.errors.iter().any(|error| {
                error.code == "S08" && error.message.contains("expects exactly 1 argument")
            }),
            "qualified constructor arity must fail in analysis: {:?}",
            arity.errors
        );

        let valid = analyze(
            r#"
fn divide(a: i32, b: i32) Option[i32] {
    if (b == 0) { ret Option.None; }
    ret Option.Some(a / b);
}

fn main() void {
    var value = divide(10, 3);
}
"#,
        );
        assert!(
            valid.errors.is_empty(),
            "valid qualified constructors keep working: {:?}",
            valid.errors
        );
    }

    #[test]
    fn generic_struct_instantiations_store_multi_slot_fields_inline() {
        // Generic structs lay out each instantiation's fields by their
        // substituted slot counts (D-030), so a fixed array or a fat `str`
        // field is accepted.
        let report = analyze(
            r#"
struct Pocket[T] { value: T, }

fn main() void {
    var p = Pocket { value: [1, 2, 3] };
    var q = Pocket { value: "text" };
}
"#,
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);
    }

    #[test]
    fn fn_value_layouts_are_recorded_for_concrete_and_specialized_functions() {
        let report = analyze(
            r#"
fn identity[T](value: T) T { ret value; }

fn add(a: i32, b: i32) i32 { ret a + b; }

fn collect(...items: i32) void { ret; }

fn main() void {
    var x = identity[i32](add(1, 2));
    collect(x, 3);
}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "unexpected errors: {:?}",
            report.errors
        );
        let identity = report
            .fn_value_layouts
            .get("identity<i32>")
            .expect("specialization layout recorded");
        assert_eq!(identity.params.len(), 1);
        assert_eq!(
            identity.params[0].layout,
            crate::runtime_layout::RuntimeValueLayout::Slot
        );
        assert_eq!(
            identity.result.layout,
            crate::runtime_layout::RuntimeValueLayout::Slot
        );
        let add = report
            .fn_value_layouts
            .get("add")
            .expect("concrete function layout recorded");
        assert_eq!(add.params.len(), 2);
        let collect = report
            .fn_value_layouts
            .get("collect")
            .expect("variadic function layout recorded");
        assert!(collect.params.is_empty());
        assert_eq!(
            collect.variadic_element.map(|element| element.layout),
            Some(crate::runtime_layout::RuntimeValueLayout::Slot)
        );
    }

    #[test]
    fn array_set_layout_records_the_real_signature() {
        let report = analyze(
            r#"
struct Array[T] { marker: usize, }

impl Array[T] {
    fn new() Array[T] { ret Array { marker: 0 }; }

    fn set(self: &Array[T]!, idx: usize, val: T) void { ret; }
}

fn main() void {
    var values: Array[i32] = Array.new();
    values[0] = 1;
}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "unexpected errors: {:?}",
            report.errors
        );
        let set = report
            .fn_value_layouts
            .get("Array.set<i32>")
            .expect("Array.set specialization layout recorded");
        assert_eq!(
            set.params.len(),
            3,
            "Array.set must record receiver, index, and value: {:?}",
            set.params
        );
        assert!(
            set.params
                .iter()
                .all(|param| param.layout == crate::runtime_layout::RuntimeValueLayout::Slot)
        );
        assert_eq!(
            set.params[2].move_kind,
            crate::runtime_layout::MoveKind::Plain
        );
    }

    #[test]
    fn index_assignment_preserves_an_unsafe_array_set_boundary() {
        let report = analyze(
            r#"
struct Array[T] { marker: usize }
impl Array[T] {
    fn new() Array[T] { ret Array { marker: 0 }; }
    unsafe fn set(self: &Array[T]!, idx: usize, value: T) void {}
}
fn main() void {
    var values: Array[i32] = Array.new();
    values[0] = 1;
}
"#,
        );
        assert!(report.errors.iter().any(|error| {
            error.code == "S11" && error.message.contains("indexed assignment requires unsafe")
        }));
    }

    #[test]
    fn array_set_layout_marks_owned_elements() {
        let report = analyze(
            r#"
struct String { marker: usize, }

struct Array[T] { marker: usize, }

impl Array[T] {
    fn new() Array[T] { ret Array { marker: 0 }; }

    fn set(self: &Array[T]!, idx: usize, val: T) void { ret; }
}

fn main() void {
    var values: Array[String] = Array.new();
    var word = String { marker: 0 };
    values[0] = word;
}
"#,
        );
        let set = report
            .fn_value_layouts
            .get("Array.set<String>")
            .expect("Array.set[String] specialization layout recorded");
        assert_eq!(set.params.len(), 3);
        assert_eq!(
            set.params[2].move_kind,
            crate::runtime_layout::MoveKind::Owned
        );
    }

    #[test]
    fn unrelated_named_types_are_not_compatible() {
        let report = analyze(
            r#"
struct Left { value: i32, }
struct Right { value: i32, }

fn consume(value: Left) void { ret; }

fn main() void {
    var value = Right { value: 1 };
    consume(value);
}
"#,
        );
        assert!(report.errors.iter().any(|error| {
            error.code == "S08" && error.message.contains("expected Left, got Right")
        }));
    }

    #[test]
    fn any_is_an_ordinary_identifier() {
        // The reserved runtime `any` type is gone: `any` names functions,
        // methods and variables, and as a type it is an unknown name.
        let report = analyze(
            r#"
struct Flags { set: bool, }
impl Flags { fn any(self: &Flags) bool { ret self.set; } }

fn any(left: bool, right: bool) bool { ret left || right; }

fn main() i32 {
    const any_set = any(false, true);
    const flags = Flags { set: any_set };
    var count: i32 = 0;
    if flags.any() { count = 1; }
    const any = count;
    ret any;
}
"#,
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        let unknown = analyze("fn main() void { var value: any = 42; }");
        assert!(
            unknown.errors.iter().any(|error| error.message.contains("any")),
            "{:?}",
            unknown.errors
        );
    }

    #[test]
    fn any_no_longer_implicitly_reinterprets_concrete_values() {
        let report = analyze(
            r#"
fn main() void {
    var erased: any = 42;
    var text: str = erased;
    var pointer: *u8 = erased;
}
"#,
        );
        assert!(report.errors.iter().any(|error| {
            error.code == "S01" && error.message.contains("declared any, got i32")
        }));
        assert!(report.errors.iter().any(|error| {
            error.code == "S01" && error.message.contains("declared str, got any")
        }));
        assert!(report.errors.iter().any(|error| {
            error.code == "S01" && error.message.contains("declared *u8, got any")
        }));
    }

    #[test]
    fn display_variadics_take_values_of_any_displayable_type() {
        let report = analyze(
            r#"
fn render(template: str, ...args: Display) void { ret; }

fn main() void {
    render("{} {}", 42, "answer");
}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "Display variadics accept any displayable value: {:?}",
            report.errors
        );
    }

    #[test]
    fn for_loops_accept_has_next_next_iterators() {
        let report = analyze(
            r#"
struct Countdown { left: i32, }
impl Countdown {
    fn has_next(self: &Countdown) bool { ret self.left > 0; }
    fn next(self: &Countdown!) Option[i32] {
        if (self.left == 0) { ret None; }
        self.left = self.left - 1;
        ret Some(self.left);
    }
}

fn main() i32 {
    var total: i32 = 0;
    for value : Countdown { left: 3 } { total = total + value; }
    ret total;
}
"#,
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);
    }

    #[test]
    fn safe_code_cannot_store_references_beyond_a_call() {
        // D-031 temporary loans rely on every place a reference can go being
        // tracked: `ret`, captures, and (D-037 stages 2a/2b) `&T` and `&T!`
        // fields, whose stores through parameters feed `param_view_stores`.
        // Nested references stay unavailable.
        for source in [
            r#"struct Holder { r: &i32 } fn main() void {}"#,
            r#"enum Slot { Some(&i32), None } fn main() void {}"#,
            // Stage 2b: exclusive `&T!` fields keep exclusive loans.
            r#"struct Holder { r: &i32! } fn main() void {}"#,
        ] {
            let report = analyze(source);
            assert!(report.errors.is_empty(), "{source}: {:?}", report.errors);
        }
        let stored = analyze(
            r#"struct R { r: &i32 } fn keep(out: &R!, p: &i32) void { out.r = p; }
               fn main() i32 { const y: i32 = 0; var w = R { r: &y }; var x: i32 = 7; keep(&w!, &x); x = 3; ret *w.r; }"#,
        );
        assert!(
            stored.errors.iter().any(|error| error.code == "S10" && error.message.contains("cannot mutate `x`")),
            "{:?}",
            stored.errors
        );
        // A reference to a closure with borrowed signature borrows it too.
        let report = analyze(r#"struct Holder { r: &fn(&i32) &i32 } fn main() void {}"#);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
    }

    #[test]
    fn trait_qualified_method_calls_are_reported() {
        // `Trait.method(value)` crashed codegen ("no register is bound").
        let report = analyze(
            r#"trait Take { fn take(self: Self) i32; } struct A { v: i32 } impl Take for A { fn take(self: A) i32 { ret self.v; } } fn main() i32 { const a = A { v: 4 }; const n: i32 = Take.take(a); ret n; }"#,
        );
        assert!(
            report.errors.iter().any(|error| error.code == "S06"
                && error.message.contains("instead of `Take.take(value, ...)`")),
            "{:?}",
            report.errors
        );
        let method = analyze(
            r#"trait Take { fn take(self: Self) i32; } struct A { v: i32 } impl Take for A { fn take(self: A) i32 { ret self.v; } } fn main() i32 { const a = A { v: 4 }; ret a.take(); }"#,
        );
        assert!(method.errors.is_empty(), "{:?}", method.errors);
    }

    #[test]
    fn unknown_methods_on_structs_and_scalars_are_reported() {
        // These calls were accepted with an unknown result type.
        let report = analyze(
            r#"
struct Point { x: i32, }
impl Point { fn norm(self: &Point) i32 { ret self.x; } }

fn main() void {
    const p = Point { x: 1 };
    p.norm();
    p.missing();
    const n: i32 = 5;
    n.nonexistent();
}
"#,
        );
        let messages: Vec<&str> = report.errors.iter().map(|error| &*error.message).collect();
        assert_eq!(
            messages,
            ["no method `missing` on type `Point`", "no method `nonexistent` on type `i32`"],
            "{:?}",
            report.errors
        );
    }

    #[test]
    fn intrinsics_outside_std_must_be_unsafe() {
        // Plan C20cm: a safe `@intrinsic("quazi.free")` freed a live
        // `String` from safe code.
        let report = analyze(
            r#"
@intrinsic("quazi.free") fn ff(s: str) void;
struct H { }
impl H { @intrinsic("quazi.free") fn gg(s: str) void; }
@intrinsic("quazi.free") unsafe fn hh(s: str) void;
fn main() void { const s = String.from("x"); unsafe { hh(s.as_str()); } }
"#,
        );
        let rejected: Vec<_> = report.errors.iter().filter(|error| error.code == "S14").collect();
        assert_eq!(rejected.len(), 2, "{:?}", report.errors);
        assert!(rejected.iter().all(|error| error.message.contains("must be an `unsafe fn`")), "{rejected:?}");
    }

    #[test]
    fn unsafe_functions_are_not_function_values() {
        // Review of C20cm: a `fn` type carries no `unsafe` marker, so
        // `const f = hh; f(..)` called an `unsafe fn` from safe code.
        let report = analyze(
            r#"
unsafe fn hh(s: str) void { }
@syscall(39) fn getpid() i64;
fn apply(g: fn(str) void, s: str) void { g(s); }
fn main() void {
    const f = hh;
    const g: fn() i64 = getpid;
    apply(hh, "x");
}
"#,
        );
        let rejected: Vec<_> = report
            .errors
            .iter()
            .filter(|error| error.message.contains("cannot be used as a function value"))
            .collect();
        assert_eq!(rejected.len(), 3, "{:?}", report.errors);
    }

    #[test]
    fn unknown_methods_on_enums_are_reported() {
        // `o.take()` of an `Option` reached code generation as a missing
        // `Option.take<Res>` specialization.
        let report = analyze(
            r#"
enum Shape { Dot, Line(i32), }
impl Shape { fn size(self: &Shape) i32 { ret 1; } }

fn main() void {
    const s = Shape.Line(2);
    s.size();
    s.missing();
    var o: Option[i32] = Option.Some(3);
    const t: Option[i32] = o.take();
    const u = Option.Some(4);
}
"#,
        );
        let messages: Vec<&str> = report.errors.iter().map(|error| &*error.message).collect();
        assert_eq!(
            messages,
            ["no method `missing` on type `Shape`", "no method `take` on type `Option[i32]`"],
            "{:?}",
            report.errors
        );
    }

    #[test]
    fn associated_calls_check_arity_and_argument_types() {
        // `Type.function(...)` skipped both checks; an owned value passed for
        // a `str` parameter then reached the callee as a raw handle.
        let report = analyze(
            r#"
struct Kit { size: i32, }
impl Kit {
    fn count(text: str) usize { ret text.len(); }
}

fn main() void {
    const flag: bool = true;
    Kit.count(flag);
    Kit.count("a", "b");
    Kit.count("fine");
}
"#,
        );
        let codes: Vec<&str> = report.errors.iter().map(|error| &*error.code).collect();
        assert_eq!(codes, ["S08", "S10"], "{:?}", report.errors);
    }

    #[test]
    fn str_variadic_without_template_is_an_ordinary_typed_variadic() {
        // No fixed `str` template and no `@format`: arguments are checked as
        // `str` values, not display-converted, and no literal is a template.
        let report = analyze(
            r#"
fn count(...values: str) usize { ret values.len(); }

fn main() void {
    count("a {{", "b");
    count(5);
}
"#,
        );
        let errors: Vec<&str> = report.errors.iter().map(|error| &*error.code).collect();
        assert_eq!(errors, ["S08"], "{:?}", report.errors);
    }

    #[test]
    fn generic_instances_are_invariant() {
        let integer_width = analyze(
            r#"
struct Box[T] { value: T, }
fn consume(value: Box[u64]) void { ret; }
fn main() void { const narrow: i32 = 1; const boxed = Box { value: narrow }; consume(boxed); consume(Box { value: narrow }); }
"#,
        );
        assert!(integer_width.errors.iter().any(|error| {
            error.code == "S08" && error.message.contains("expected Box[u64], got Box[i32]")
        }), "{:?}", integer_width.errors);
        assert!(integer_width.errors.iter().any(|error| {
            error.code == "S01" && error.message.contains("expected `u64`, found `i32`")
        }), "{:?}", integer_width.errors);

        let owned_vs_view = analyze(
            r#"
struct String { data: str, }
struct Array[T] { value: T, }
fn consume(value: Array[str]) void { ret; }
fn main() void {
    var text = String { data: "owned" };
    consume(Array { value: text });
}
"#,
        );
        assert!(owned_vs_view.errors.iter().any(|error| {
            error.code == "S08"
                && error
                    .message
                    .contains("field 'value': expected str, got String")
        }), "{:?}", owned_vs_view.errors);
    }

    #[test]
    fn borrowed_str_does_not_implicitly_become_owned_string() {
        let report = analyze(
            r#"
struct String { data: str, len: usize, cap: usize, }

fn consume(value: String) void { ret; }

fn main() void {
    consume("borrowed");
}
"#,
        );
        assert!(report.errors.iter().any(|error| {
            error.code == "S08" && error.message.contains("expected String, got &str")
        }));
    }

    #[test]
    fn generic_index_operator_returns_the_concrete_element_type() {
        let report = analyze(
            r#"
trait Index[I, O] {
    fn index(i: I) O;
}

struct Rune { value: i32, }
struct Array[T] { value: T, }
struct String { data: str, }

impl Index[isize, Rune] for str {
    fn index(self: str, i: isize) Rune { ret Rune { value: 1 }; }
}

impl Index[usize, T] for Array[T] {
    fn index(self: Array[T], i: usize) T { ret self.value; }
}

impl String {
    fn trim(self: String) String { ret self; }
}

fn consume(lines: Array[String]) void {
    const line = lines[0];
    line.trim();
}

impl Index[isize, Rune] for String {
    fn index(self: String, i: isize) Rune { ret self.data[i]; }
}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "generic index result should resolve to String: {:?}",
            report.errors
        );
    }

    #[test]
    fn index_operator_accepts_multi_slot_results() {
        let report = analyze(
            r#"
trait Index[I, O] {
    fn index(i: I) O;
}

struct Array { marker: usize, }

impl Index[usize, [i32; 2]] for Array {
    fn index(self: Array, i: usize) [i32; 2] { ret [0, 0]; }
}

fn main() void {
    var lines = Array { marker: 0 };
    var line = lines[0];
}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "multi-slot index result should be accepted: {:?}",
            report.errors
        );
    }

    #[test]
    fn missing_associated_function_is_a_semantic_error() {
        let report = analyze(
            r#"
struct Document { value: i32, }

fn main() void {
    var document = Document.new();
}
"#,
        );
        assert!(report.errors.iter().any(|error| {
            error.code == "S04"
                && error
                    .message
                    .contains("associated function `Document.new` does not exist")
        }));
    }

    #[test]
    fn move_in_if_branch_conservatively_blocks_later_use() {
        let report = analyze(
            r#"
struct Val { n: i32, }

fn consume(v: Val) void { ret; }

fn main() void {
    var v: Val;
    var cond: bool = 1 == 1;
    if (cond) {
        consume(v);
    }
    consume(v);
}
"#,
        );
        assert!(
            report
                .errors
                .iter()
                .any(|e| e.code == "S10" && e.message.contains("use of moved value 'v'")),
            "conservative branch merge: move in if-branch should block post-if use, got: {:?}",
            report.errors.iter().map(|e| &e.message).collect::<Vec<_>>()
        );
    }

    #[test]
    fn main_may_return_never() {
        let report = analyze(
            r#"
fn main() ! {
}
"#,
        );
        assert!(
            !report
                .errors
                .iter()
                .any(|e| e.message.contains("main() return type must")),
            "main returning ! should be accepted, got {:?}",
            report.errors
        );
    }

    #[test]
    fn main_with_array_str_args_is_valid() {
        let report = analyze(
            r#"
fn main(args: Array[str]) i32 {
    ret args.len() as i32;
}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "main(args: Array[str]) should be accepted, got {:?}",
            report.errors
        );
        assert!(report.main_takes_args, "main_takes_args flag should be set");
    }

    #[test]
    fn main_with_invalid_param_is_error() {
        let report = analyze(
            r#"
fn main(x: i32) i32 {
    ret x;
}
"#,
        );
        assert!(
            report
                .errors
                .iter()
                .any(|e| e.message.contains("main() must take either no parameters")),
            "expected main parameter error, got {:?}",
            report.errors
        );
    }

    #[test]
    fn array_to_slice_coercion_is_rejected_with_clear_error() {
        let report = analyze(
            r#"
fn sum(s: [i32]) i32 { ret 0; }

fn main() i32 {
    var arr = [1, 2, 3];
    ret sum(arr);
}
"#,
        );
        assert!(
            report
                .errors
                .iter()
                .any(|e| e.message.contains("slice parameter")
                    && e.message.contains("pass `&` of the fixed-size array")),
            "expected clear array-to-slice error, got {:?}",
            report.errors
        );
        // `&arr` lends the array as a slice (plan C15 stage B1).
        let lent = analyze("fn sum(s: [i32]) i32 { ret 0; }\nfn main() i32 { var arr = [1, 2, 3]; ret sum(&arr); }\n");
        assert!(lent.errors.is_empty(), "{:?}", lent.errors);
    }

    #[test]
    fn impl_method_call_resolves_to_method_return_type() {
        let report = analyze(
            r#"
struct Counter { val: i32, }

impl Counter {
    fn get(self: &Counter) i32 { ret self.val; }
    fn inc(self: &Counter, n: i32) Counter { ret Counter { val: self.val + n }; }
}

fn main() void {
    var c: Counter = Counter { val: 0 };
    var n: i32 = c.get();
    var c2: Counter = c.inc(1);
}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "impl method call should not produce errors: {:?}",
            report.errors
        );
    }

    #[test]
    fn inherent_impl_no_trait_is_accepted() {
        let report = analyze(
            r#"
struct Point { x: i32, y: i32, }

impl Point {
    fn x_val(self: Point) i32 { ret self.x; }
}

fn main() void {
    var p: Point = Point { x: 1, y: 2 };
    var x: i32 = p.x_val();
}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "inherent impl should not produce errors: {:?}",
            report.errors
        );
    }

    #[test]
    fn trait_impl_method_call_resolves_type() {
        let report = analyze(
            r#"
trait Display { fn label(self: &Self) str; }

struct Tag { name: str, }

impl Display for Tag {
    fn label(self: &Tag) str { ret self.name; }
}

fn main() void {
    var t: Tag = Tag { name: "hello" };
    var s: str = t.label();
}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "trait impl method call should not produce errors: {:?}",
            report.errors
        );
    }

    #[test]
    fn impl_method_duplicate_is_error() {
        let report = analyze(
            r#"
struct Foo { x: i32, }

impl Foo {
    fn get(self: Foo) i32 { ret self.x; }
}

impl Foo {
    fn get(self: Foo) i32 { ret self.x; }
}

fn main() void { ret; }
"#,
        );
        assert!(
            report
                .errors
                .iter()
                .any(|e| e.message.contains("duplicate declaration 'Foo.get'")),
            "duplicate impl method should produce error, got: {:?}",
            report.errors
        );
    }

    #[test]
    fn invalid_unused_aliases_are_mandatory_errors() {
        for source in [
            "type A = A; fn main() void {}",
            "type A = B; type B = *A; fn main() void {}",
            "type Grow[T] = Grow[[T; 1]]; fn main() void {}",
            "type Id[T] = T; type Bad = Id; fn main() void {}",
            "type Id[T] = T; type Bad = Id[i32, u32]; fn main() void {}",
        ] {
            let program = parse_program(source);
            let mut analyzer = Analyzer::new();
            analyzer.set_library_char_ranges(vec![0..source.len()]);
            let report = analyzer.analyze_program(&program);
            assert!(
                report.errors.iter().any(|error| error.code == "S14"
                    && (error.message.contains("cyclic type alias")
                        || error.message.contains("type argument"))),
                "{source}: {:?}",
                report.errors
            );
        }
    }

    #[test]
    fn alias_parameters_and_function_binders_shadow_global_aliases() {
        let report = analyze(
            "type T = u32; type Id[T] = T; fn identity[T](value: Id[T]) T { ret value; } fn main() void { var value: Id[Id[i32]] = identity[i32](7); }",
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        let mut analyzer = Analyzer::new();
        analyzer
            .type_aliases
            .insert("T".to_string(), (vec![], TypeKind::Uint32));
        let ty = TypeKind::Named {
            name: "T".to_string(),
            type_args: vec![],
        };
        assert!(
            matches!(analyzer.resolve_type_with_parameters(&ty, &["T".to_string()], Span::new(0,0,0,0)), TypeKind::Named { name, .. } if name == "T")
        );
    }

    #[test]
    fn alias_width_growth_is_rejected_before_layout() {
        let mut source = "type Double[T] = Pair[T, T]; type A0 = i32;".to_string();
        for index in 1..=14 {
            source.push_str(&format!("type A{index} = Double[A{}];", index - 1));
        }
        source.push_str("fn main() void {}");
        let report = analyze(&source);
        assert!(
            report
                .errors
                .iter()
                .any(|error| error.code == "S14" && error.message.contains("expanded type nodes")),
            "{:?}",
            report.errors
        );
    }

    #[test]
    fn declaration_alias_arity_is_checked_with_lexical_binders() {
        for source in [
            "type Id[T] = T; struct Holder { value: Id, } fn main() void {}",
            "type Id[T] = T; enum Choice { One(Id), } fn main() void {}",
            "type Id[T] = T; trait Choice { fn take(value: Id) void; } fn main() void {}",
        ] {
            let report = analyze(source);
            assert!(
                report.errors.iter().any(|error| error.code == "S14"
                    && error.message.contains("expects 1 type argument")),
                "{source}: {:?}",
                report.errors
            );
        }
        let report = analyze(
            "type T = fn() void; type U = &i32; struct Holder[T] { value: T, } enum Choice[T] { One(T), } trait Take[T] { fn take[U](value: T, other: U) T; } fn identity[T](value: T) T { ret value; } fn main() void { identity[i32](1); }",
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);
    }

    #[test]
    fn type_alias_expands_at_call_site() {
        let report = analyze(
            r#"
type Rune = u32;

fn main() void {
    var x: Rune = 42;
}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "type alias Rune = u32 should accept assignments: {:?}",
            report.errors
        );
    }

    #[test]
    fn type_alias_rejects_wrong_type() {
        let report = analyze(
            r#"
type Rune = u32;

fn main() void {
    var x: Rune = "hello";
}
"#,
        );
        assert!(
            report
                .errors
                .iter()
                .any(|e| e.message.contains("type mismatch")),
            "type alias should enforce underlying type: {:?}",
            report.errors
        );
    }

    #[test]
    fn function_name_used_as_value_has_fn_type() {
        let report = analyze(
            r#"
fn add(a: i32, b: i32) i32 { ret a + b; }

fn main() void {
    var f: fn(i32, i32) i32 = add;
}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "function name as value should type-check: {:?}",
            report.errors
        );
    }

    #[test]
    fn function_pointer_call_checks_arg_count() {
        let report = analyze(
            r#"
fn add(a: i32, b: i32) i32 { ret a + b; }

fn main() void {
    var f: fn(i32, i32) i32 = add;
    var x = f(1, 2);
}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "calling function pointer should type-check: {:?}",
            report.errors
        );
    }

    #[test]
    fn closure_expression_parses_and_typechecks() {
        let report = analyze(
            r#"
fn main() void {
    var f: fn(i32, i32) i32 = |x, y| x + y;
}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "closure expression should type-check without errors: {:?}",
            report.errors
        );
    }

    #[test]
    fn closure_has_fn_type() {
        let report = analyze(
            r#"
fn main() void {
    var f: fn(i32) i32 = |x| x + 1;
    var g: fn(i32) i32 = f;
}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "closure should have fn(i32) i32 type: {:?}",
            report.errors
        );
    }

    #[test]
    fn callable_signatures_are_runtime_shape_invariant() {
        for source in [
            "fn one() i32 { ret 1; } fn main() void { var bad: fn() f64 = one; }",
            "fn main() void { const n: i32 = 1; var bad: fn() f64 = || n; }",
            "fn identity(value: i32) i32 { ret value; } fn main() void { var bad: fn(f64) f64 = identity; }",
        ] {
            let report = analyze(source);
            assert!(
                report.errors.iter().any(|error| error.code == "S01"),
                "representation-changing callable assignment was accepted: {source}\n{:?}",
                report.errors
            );
        }

        // A literal body is a value of the declared type, as `ret 1` is in a
        // function (plan C20gn).
        let literal = analyze("fn main() void { var good: fn() f64 = || 1; }");
        assert!(literal.errors.is_empty(), "{:?}", literal.errors);

        let cast = analyze(
            "fn one() i32 { ret 1; } fn main() void { var bad: fn() f64 = one as fn() f64; }",
        );
        assert!(
            cast.errors.iter().any(|error| error.code == "S06"),
            "a cast bypassed callable signature invariance: {:?}",
            cast.errors
        );
    }

    #[test]
    fn closures_reject_untracked_ownership_and_mutable_captures() {
        // An owned capture moves into the closure and is borrowed there (В14Г).
        let owned = analyze(
            r#"struct Owned { value: i32, } fn main() void { var owned = Owned { value: 1 }; var read: fn() i32 = || owned.value; }"#,
        );
        assert!(owned.errors.is_empty(), "{:?}", owned.errors);
        // Plan item 48: borrowed parameters and results (`&T`, `str`).
        for source in [
            r#"fn main() void { var text: str = "borrowed"; var view: fn() str = || text; }"#,
            r#"fn main() void { var length: fn(str) usize = |text| text.len(); }"#,
            r#"fn main() void { var same: fn(&i32) &i32 = |value| value; }"#,
            r#"struct Owned { value: i32, } fn main() void { var make = || Owned { value: 1 }; }"#,
            r#"fn main() void { var length: fn(String) usize = |text| text.len(); }"#,
            // D-044: a closure mutates a captured `var` through `&value!`.
            r#"fn main() void { var value: i32 = 1; var bump: fn() i32 = || ++value; }"#,
        ] {
            let report = analyze(source);
            assert!(report.errors.is_empty(), "{source}: {:?}", report.errors);
        }
        for source in [
            r#"fn main() void { var bad: fn(i32) &i32 = |value| &value; }"#,
            r#"fn main() void { const value: i32 = 1; var bad: fn() i32 = || ++value; }"#,
        ] {
            let report = analyze(source);
            assert!(
                report.errors.iter().any(|error| {
                    matches!(error.code, "S07" | "S10")
                        && (error.message.contains("closure") || error.message.contains("capture"))
                }),
                "unsupported closure ownership was accepted: {source}\n{:?}",
                report.errors
            );
        }
    }

    #[test]
    fn closures_cannot_change_captures_inside_template_placeholders() {
        // Plan C20ef: D-044 does not lower template text, so a placeholder of
        // a closure body, or a closure written in a placeholder, changing a
        // by-value capture is S07; writes through a captured `&T!` and
        // shadowing parameters are not.
        let placeholder_error = |source: &str| {
            analyze(source)
                .errors
                .into_iter()
                .any(|error| error.code == "S07" && error.message.contains("placeholder"))
        };
        for source in [
            r#"fn main() void { var x: i32 = 1; var f = || "{(x = 2)}"; }"#,
            r#"fn main() void { var x: i32 = 1; var f = || "{x++}"; }"#,
            r#"fn bump(x: &i32!) i32 { ret *x; } fn main() void { var x: i32 = 1; var f = || "{bump(&x!)}"; }"#,
            r#"fn bump(x: &i32!) i32 { ret *x; } fn main() void { var x: i32 = 1; var t = "{(|| bump(&x!))()}"; }"#,
            r#"fn main() void { var x: i32 = 1; var t = "{(|| (x = 5))()}"; }"#,
            r#"fn k(x: i32) void { var f = || "{(x = 2)}"; } fn main() void {}"#,
        ] {
            assert!(placeholder_error(source), "{source}: {:?}", analyze(source).errors);
        }
        // D-044 lowers only a `var`: `&n!` of a captured parameter borrowed
        // the closure's copy.
        let parameter = analyze(r#"fn bump(x: &i32!) i32 { ret *x; } fn k(n: i32) void { var f = || bump(&n!); } fn main() void {}"#);
        assert!(
            parameter.errors.iter().any(|error| error.code == "S07"
                && error.message.contains("only a `var`")
                && error.message.contains("copy `n` into a local `var`")),
            "{:?}",
            parameter.errors
        );
        for source in [
            r#"struct S { f: i32, } fn work(p: &S!) void { var g = || "{(p.f += 1)}"; } fn main() void {}"#,
            r#"fn main() void { var x: i32 = 1; var f: fn(i32) i32 = |x| "{(x = 2)}"; }"#,
            r#"fn main() void { var x: i32 = 1; var f = || "{x + 1}"; var t = "{(|| x + 1)()}"; }"#,
        ] {
            assert!(!placeholder_error(source), "{source}: {:?}", analyze(source).errors);
        }
    }

    #[test]
    fn function_values_cannot_be_nested_or_self_assigned() {
        for source in [
            // A reference to a closure (`&fn() i32` fields, payloads, trait
            // results) only borrows it (D-038 item 8): see
            // `function_owners_may_move_on_one_path`. Self-assignment stays S10.
                        "fn one() i32 { ret 1; } fn main() void { var callback: fn() i32 = one; callback = callback; }",
            "fn one() i32 { ret 1; } fn main() void { var callback: fn() i32 = one; callback = (callback); }",
            "fn one() i32 { ret 1; } fn main() void { var callback: fn() i32 = one; (callback) = callback; }",
            "fn one() i32 { ret 1; } fn main() void { var first: fn() i32 = one; var second: fn() i32 = (first = || 2); }",
            // Using a `fn` owner after a conditional move.
            "fn consume(callback: fn() i32) void {} fn conditional(condition: bool) i32 { var callback: fn() i32 = || 1; if (condition) { consume(callback); } ret callback(); } fn main() void {}",
        ] {
            let report = analyze(source);
            assert!(
                report.errors.iter().any(|error| error.code == "S10"),
                "unsound function-value ownership was accepted: {source}\n{:?}",
                report.errors
            );
        }
    }

    #[test]
    fn function_owners_may_move_on_one_path() {
        // Path-sensitive cleanup destroys a `fn` owner only where it was not
        // moved (D-038 item 8, 2026-12-09); `match`/`if` may yield `fn` values.
        for source in [
            "fn consume(callback: fn() i32) void {} fn conditional(condition: bool) void { var callback: fn() i32 = || 1; if (condition) { consume(callback); } } fn main() void {}",
            "fn consume_bool(callback: fn() i32) bool { ret callback() > 0; } fn conditional(first: bool) void { var callback: fn() i32 = || 1; if (first) {} else if (consume_bool(callback)) {} } fn main() void {}",
            "fn pick(k: i32) fn() i32 { const f: fn() i32 = || 1; const g: fn() i32 = || 2; ret match k { 1: f, _: g }; } fn main() void {}",
            "struct Holder { callback: &fn() i32, } fn main() void {}",
            "enum Holder { Callback(&fn() i32), } fn main() void {}",
            "trait Valid { fn callbacks(self: &Self) &fn() i32; } fn main() void {}",
        ] {
            let report = analyze(source);
            assert!(report.errors.is_empty(), "safe conditional `fn` move rejected: {source}\n{:?}", report.errors);
        }
    }

    #[test]
    fn closure_parameter_shadowing_does_not_move_outer_owner() {
        let report = analyze(
            r#"struct Owned { value: i32, } fn consume(value: Owned) void {} fn main() void { var value = Owned { value: 1 }; var identity: fn(i32) i32 = |value| value; consume(value); }"#,
        );
        assert!(
            report.errors.is_empty(),
            "closure parameter shadowing affected the outer owner: {:?}",
            report.errors
        );
    }

    #[test]
    fn closure_parameters_require_contextual_types() {
        let report = analyze(
            r#"
fn main() void {
    var f = |value| value;
}
"#,
        );
        assert!(
            report.errors.iter().any(|error| {
                error.code == "S14" && error.message.contains("cannot be inferred")
            })
        );
    }

    #[test]
    fn closure_arguments_use_the_parameter_function_type() {
        let report = analyze(
            r#"
fn apply(callback: fn(i32) i32, value: i32) i32 { ret callback(value); }
fn main() void {
    var answer: i32 = apply(|value| value + 1, 41);
}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "closure arguments should inherit the parameter signature: {:?}",
            report.errors
        );

        let wrong_return = analyze(
            r#"
fn apply(callback: fn(i32) str) str { ret callback(1); }
fn main() void { apply(|value| value + 1); }
"#,
        );
        assert!(wrong_return.errors.iter().any(|error| {
            error.code == "S01" && error.message.contains("closure return type mismatch")
        }));
    }

    #[test]
    fn closure_arguments_use_context_for_all_callable_routes() {
        for source in [
            r#"
fn apply(callback: fn(i32) i32) i32 { ret callback(1); }
fn main() void {
    var callable: fn(fn(i32) i32) i32 = apply;
    var answer: i32 = callable(|value| value + 1);
}
"#,
            r#"
struct Runner {}
impl Runner {
    fn static_apply(callback: fn(i32) i32) i32 { ret callback(1); }
    fn apply(self: Runner, callback: fn(i32) i32) i32 { ret callback(1); }
}
fn main() void {
    var runner = Runner {};
    var first: i32 = Runner.static_apply(|value| value + 1);
    var second: i32 = runner.apply(|value| value + 1);
}
"#,
            r#"
trait Apply { fn apply(self: Self, callback: fn(i32) i32) i32; }
fn invoke(value: dyn Apply) i32 { ret value.apply(|item| item + 1); }
"#,
        ] {
            let report = analyze(source);
            assert!(
                report.errors.is_empty(),
                "callable route should provide closure parameter types for {source}: {:?}",
                report.errors
            );
        }

        let module_report = analyze_module_pair(
            "pub fn apply(callback: fn(i32) i32) i32 { ret callback(1); }",
            "import helpers; fn main() void { var answer: i32 = helpers.apply(|value| value + 1); }",
        );
        assert!(
            module_report.errors.is_empty(),
            "module-qualified calls should provide closure parameter types: {:?}",
            module_report.errors
        );
    }

    #[test]
    fn module_qualified_type_references_canonicalize_to_the_declaration() {
        let report = analyze_module_pair(
            r#"
pub enum FsError { NotFound, Other, }

pub fn read_file(path: str) Result[str, FsError] {
    ret Result.Err(FsError.NotFound);
}
"#,
            r#"
import helpers;
fn main() void {
    const read: Result[str, helpers.FsError] = helpers.read_file("/proc/version");
}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "module-qualified type annotation should unify with the declaration: {:?}",
            report.errors
        );
    }

    fn visibility_errors(report: &SemanticReport) -> Vec<&str> {
        report
            .errors
            .iter()
            .filter(|error| error.code == "S04")
            .map(|error| error.message.as_str())
            .collect()
    }

    #[test]
    fn unimported_type_from_another_source_is_not_visible() {
        let module = "pub struct Point { x: i32, }\npub fn origin() i32 { ret 0; }\n";
        for main in [
            "fn take(p: Point) i32 { ret p.x; }\nfn main() i32 { ret 0; }",
            "fn main() i32 { const p = Point { x: 1 }; ret p.x; }",
            "fn main() i32 { const p: [Point; 1] = [helpers.make()]; ret 0; }",
        ] {
            let report = analyze_module_pair(module, main);
            assert!(
                visibility_errors(&report)
                    .contains(&"type 'Point' is not imported into this file"),
                "{main}: {:?}",
                report.errors
            );
        }
    }

    #[test]
    fn qualified_import_and_local_names_keep_type_visibility() {
        let module = "pub struct Point { x: i32, }\npub fn origin() Point { ret Point { x: 0 }; }\n";
        let report = analyze_module_pair(
            module,
            r#"
import helpers;
fn shift[Point](value: Point) Point { ret value; }
fn main() i32 {
    const p: helpers.Point = helpers.origin();
    const Point = 3;
    ret p.x + shift(Point);
}
"#,
        );
        assert!(visibility_errors(&report).is_empty(), "{:?}", report.errors);
    }

    #[test]
    fn type_visibility_covers_namespace_values_scoped_locals_and_self() {
        let module = "pub struct Point { x: i32, }\nstruct Secret { v: i32, }\nimpl Secret { pub fn mk() Secret { ret Secret { v: 1 }; } }\npub fn noop() void {}\n";
        let report = analyze_module_pair(
            module,
            "import helpers;\nfn main() i32 { const s = helpers.Secret.mk(); ret s.v; }",
        );
        assert!(
            visibility_errors(&report)
                .contains(&"type 'helpers.Secret' is not imported into this file"),
            "{:?}",
            report.errors
        );
        // An enum variant spelled like a type is not a module path.
        let report = analyze_module_pair(
            "pub trait Write { fn flush() void; }\npub fn noop() void {}\n",
            "enum Mode { Read, Write, }\nfn main() i32 { const mode = Mode.Write; ret 0; }",
        );
        assert!(visibility_errors(&report).is_empty(), "{:?}", report.errors);
        // A local named like a type stops shadowing it when its block ends.
        let report = analyze_module_pair(
            module,
            "fn main() i32 { if (true) { const Point = 3; } const p = Point { x: 1 }; ret p.x; }",
        );
        assert!(
            visibility_errors(&report)
                .contains(&"type 'Point' is not imported into this file"),
            "{:?}",
            report.errors
        );
        let report = analyze_module_pair(
            module,
            "struct Node { v: i32, next: *Self, }\nfn main() i32 { ret 0; }",
        );
        assert_eq!(
            visibility_errors(&report),
            ["'Self' is only available inside traits and impl blocks"],
            "{:?}",
            report.errors
        );
    }

    #[test]
    fn unknown_type_annotation_is_rejected() {
        let report = analyze(
            "fn take(value: Missing) i32 { ret 0; }\nfn main() i32 { ret 0; }",
        );
        // Parser-only clients have no source map; loader-backed analysis rejects.
        assert!(visibility_errors(&report).is_empty(), "{:?}", report.errors);
        let report = analyze_module_pair(
            "pub fn noop() void {}\n",
            "fn take(value: Missing) i32 { ret 0; }\nfn main() i32 { ret 0; }",
        );
        assert_eq!(
            visibility_errors(&report),
            ["unknown type 'Missing'"],
            "{:?}",
            report.errors
        );
        // A literal of a type that no declaration names built a block.
        let report = analyze_module_pair(
            "pub fn noop() void {}\n",
            "fn main() i32 { const value = Missing { count: 4 }; ret 0; }",
        );
        assert_eq!(
            visibility_errors(&report),
            ["unknown type 'Missing'"],
            "{:?}",
            report.errors
        );
    }

    #[test]
    fn generic_struct_field_access_returns_substituted_type() {
        let report = analyze(
            r#"
struct Pair[A, B] { first: A, second: B, }

fn main() void {
    var p: Pair[i32, str] = Pair { first: 1, second: "hi" };
    var x: i32 = p.first;
    var y: str = p.second;
}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "generic struct field access should type-check: {:?}",
            report.errors
        );
    }

    #[test]
    fn generic_struct_field_wrong_type_is_error() {
        let report = analyze(
            r#"
struct Box[T] { val: T, }

fn main() void {
    var b: Box[i32] = Box { val: 1 };
    var s: str = b.val;
}
"#,
        );
        assert!(
            report
                .errors
                .iter()
                .any(|e| e.message.contains("type mismatch")),
            "accessing i32 field as str should be an error: {:?}",
            report.errors
        );
    }

    #[test]
    fn trait_method_slots_are_recorded() {
        let report = analyze(
            r#"
trait Drawable { fn draw(self: str) void; fn area(self: str) i32; }
fn main() void { }
"#,
        );
        let slots = report
            .trait_method_slots
            .get("Drawable")
            .expect("Drawable slots must exist");
        assert_eq!(slots[0], "draw", "draw should be slot 0");
        assert_eq!(slots[1], "area", "area should be slot 1");
    }

    #[test]
    fn dynamic_trait_calls_preserve_concrete_signatures() {
        let report = analyze(
            r#"
trait Metric {
    fn value(self: &Self) i32;
    fn add(self: &Self, delta: i32) i32;
}

fn read(metric: dyn Metric) i32 {
    var current: i32 = metric.value();
    ret metric.add(current);
}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "dynamic calls should retain declared parameter and return types: {:?}",
            report.errors
        );

        let wrong_arg = analyze(
            r#"
trait Parser { fn parse(text: str) i32; }
fn read(parser: dyn Parser) i32 { ret parser.parse(42); }
"#,
        );
        assert!(wrong_arg.errors.iter().any(|error| {
            error.code == "S08" && error.message.contains("expected str, got i32")
        }));
    }

    #[test]
    fn dynamic_trait_calls_reject_self_typed_results() {
        let report = analyze(
            r#"
trait Clone { fn clone() Self; }
fn duplicate(value: dyn Clone) void { value.clone(); }
"#,
        );
        assert!(
            report
                .errors
                .iter()
                .any(|error| { error.code == "S14" && error.message.contains("not object-safe") })
        );
    }

    #[test]
    fn dynamic_trait_calls_reject_generic_and_self_parameter_signatures() {
        let generic_trait = analyze(
            r#"
trait Factory[T] { fn make() T; }
fn create(value: dyn Factory) void { value.make(); }
"#,
        );
        assert!(generic_trait.errors.iter().any(|error| {
            error.code == "S14" && error.message.contains("unresolved generic parameters")
        }));

        let generic_method = analyze(
            r#"
trait Factory { fn make[T]() T; }
fn create(value: dyn Factory) void { value.make(); }
"#,
        );
        assert!(
            generic_method.errors.iter().any(|error| {
                error.code == "S14" && error.message.contains("method is generic")
            })
        );

        let self_parameter = analyze(
            r#"
trait Compare { fn compare(other: Self) bool; }
fn compare(value: dyn Compare) void { value.compare(value); }
"#,
        );
        assert!(self_parameter.errors.iter().any(|error| {
            error.code == "S14" && error.message.contains("parameter contains `Self`")
        }));
    }

    #[test]
    fn integers_do_not_convert_to_c_callbacks() {
        for source in [
            r#"@repr(C) type CB = fn(i64) i64; fn take(c: CB) void {} fn main() void { const n: u64 = 99; take(n); }"#,
            r#"@repr(C) type CB = fn(i64) i64; fn main() void { const c: CB = 77; }"#,
            r#"@repr(C) type CB = fn(i64) i64; fn main() void { const c: CB = 0; const n: u64 = c; }"#,
        ] {
            let result = analyze(source);
            assert!(
                result.errors.iter().any(|error| error.code == "S01" || error.code == "S08"),
                "{source}: {:?}",
                result.errors
            );
        }
        let null = analyze(
            r#"@repr(C) type CB = fn(i64) i64; fn is_null(c: CB) bool { ret c == 0 || 0 == c; } fn pick(b: bool, c: CB) CB { ret if b { 0 } else { c }; } fn main() void { const c: CB = 0; const b = is_null(c); const a = [c, 0]; const d = [0, c]; }"#,
        );
        assert!(null.errors.is_empty(), "{:?}", null.errors);
        let address = analyze(
            r#"@repr(C) type CB = fn(i64) i64; fn same(c: CB, i: u64) bool { ret c == i; }"#,
        );
        assert!(address.errors.iter().any(|error| error.code == "S06"), "{:?}", address.errors);
        let tables = analyze(
            r#"@repr(C) type CB = fn(i64) i64; fn main() void { const a: [CB; 2] = [0, 0]; const b: [[CB; 1]; 1] = [[0]]; }"#,
        );
        assert!(tables.errors.is_empty(), "{:?}", tables.errors);
        for source in [
            r#"@repr(C) type CB = fn(i64) i64; fn f(z: CB, k: i64) void { const u = match k { 1: 0, 2: 5, _: z }; }"#,
            r#"@repr(C) type CB = fn(i64) i64; fn f(z: CB, n: i32) void { const a = [0, n, z]; }"#,
            r#"@repr(C) type CB = fn(i64) i64; fn f() void { const a: [CB; 3] = [0, 0]; }"#,
        ] {
            let result = analyze(source);
            assert!(result.errors.iter().any(|error| error.code == "S01"), "{source}: {:?}", result.errors);
        }
    }

    #[test]
    fn c_function_pointers_stay_apart_from_fn_values_in_type_arguments() {
        for source in [
            r#"@repr(C) type CB = fn(i64) i64; fn run(o: Option[fn(i64) i64]) i64 { ret 0; } fn take(o: Option[CB]) i64 { ret run(o); }"#,
            r#"@repr(C) type CB = fn(i64) i64; fn take(o: Option[fn(i64) i64]) void { const p: Option[CB] = o; }"#,
        ] {
            let result = analyze(source);
            assert!(
                result.errors.iter().any(|error| error.code == "S01" || error.code == "S08"),
                "{source}: {:?}",
                result.errors
            );
        }
        let matching = analyze(
            r#"@repr(C) type CB = fn(i64) i64; fn run(o: Option[CB]) i64 { ret 0; } fn take(o: Option[CB]) i64 { ret run(o); }"#,
        );
        assert!(matching.errors.is_empty(), "{:?}", matching.errors);
    }

    #[test]
    fn exclusive_str_views_lend_as_loaded_views() {
        let lent = analyze(
            r#"fn show(s: &str) void {} fn ex[T](r: &T!) &T { ret r; } fn main() void { var s: str = "x"; const r: &str! = &s!; show(r); var n: i64 = 1; const m: &i64 = ex(&n!); }"#,
        );
        assert!(lent.errors.is_empty(), "{:?}", lent.errors);
        let marked = lent
            .annotated_exprs
            .iter()
            .filter(|annotation| annotation.exclusive_view_lend)
            .count();
        // `show(r)` (a `str` view) and `ret r` (a type parameter); not `&n!`.
        assert_eq!(marked, 2, "{:?}", lent.annotated_exprs);
        let array = analyze(
            r#"fn main() void { var s: str = "x"; const a: [&str!; 1] = [&s!]; const b: [&str; 1] = a; }"#,
        );
        assert!(array.errors.iter().any(|error| error.code == "S01"), "{:?}", array.errors);
    }

    #[test]
    fn function_values_keep_reference_mutability() {
        for source in [
            r#"fn clear(s: &i64!) i64 { ret 0; } fn main() void { const h: fn(&i64) i64 = clear; }"#,
            r#"fn clear(s: &i64!) i64 { ret 0; } fn lend(cb: fn(&i64) i64) i64 { ret 0; } fn main() void { const z = lend(clear); }"#,
            r#"fn clear(s: &i64!) i64 { ret 0; } fn pick() fn(&i64) i64 { ret clear; }"#,
            r#"type F = fn(&i64) i64; type G = fn(&i64!) i64; fn clear(s: &i64!) i64 { ret 0; } fn put(f: &F!) void { } fn main() void { var g: G = clear; put(&g!); }"#,
        ] {
            let result = analyze(source);
            assert!(
                result.errors.iter().any(|error| error.code == "S01" || error.code == "S08"),
                "{source}: {:?}",
                result.errors
            );
        }
        let matching = analyze(
            r#"fn peek(s: &i64) i64 { ret *s; } fn bump(s: &i64!) i64 { ret *s; } fn lend(cb: fn(&i64) i64) i64 { ret 0; } fn main() void { const h: fn(&i64) i64 = peek; const g: fn(&i64!) i64 = bump; const z = lend(peek); }"#,
        );
        assert!(matching.errors.is_empty(), "{:?}", matching.errors);
    }

    #[test]
    fn trait_implementations_keep_shared_reference_parameters_shared() {
        // Plan C20en: calls through the trait (`g[0]`, `Display`, bounds,
        // `dyn`) lend what the trait declares, so an implementation cannot
        // take a shared `&T` (the receiver too) exclusively.
        let lends_shared = |source: &str| {
            analyze(source)
                .errors
                .into_iter()
                .any(|error| error.code == "S14" && error.message.contains("must match it exactly"))
        };
        for source in [
            r#"trait At { fn at(self: &Self, i: usize) i64; } struct G { n: i64 } impl At for G { fn at(self: &G!, i: usize) i64 { ret self.n; } }"#,
            r#"trait P { fn poke(self: &Self, w: &i64) i64; } struct S { n: i64 } impl P for S { fn poke(self: &S, w: &i64!) i64 { ret *w; } }"#,
            r#"trait P { fn t(self: &Self, o: Option[&i64]) i64; } struct S { n: i64 } impl P for S { fn t(self: &S, o: Option[&i64!]) i64 { ret 0; } }"#,
            r#"trait P { fn t(self: &Self, g: fn(&i64) &i64) i64; } struct S { n: i64 } impl P for S { fn t(self: &S, g: fn(&i64) &i64!) i64 { ret 0; } }"#,
            r#"trait P { fn t(self: &Self, h: fn(fn(&i64) i64) i64) i64; } struct S { n: i64 } impl P for S { fn t(self: &S, h: fn(fn(&i64!) i64) i64) i64 { ret 0; } }"#,
            r#"trait P { fn t(self: &Self, g: fn(&i64) i64) i64; } struct S { n: i64 } impl P for S { fn t(self: &S, g: fn(&i64!) i64) i64 { ret 0; } }"#,
        ] {
            assert!(lends_shared(source), "{source}: {:?}", analyze(source).errors);
        }
        // A returned function cannot take exclusively what callers lend shared.
        let returned = analyze(
            r#"trait M { fn mk(self: &Self) fn(&i64) i64; } struct S { n: i64 } impl M for S { fn mk(self: &S) fn(&i64!) i64 { ret 0; } }"#,
        );
        assert!(
            returned.errors.iter().any(|error| error.code == "S14" && error.message.contains("must match the trait exactly")),
            "{:?}",
            returned.errors
        );
        // Matching mutability is accepted, and so is a returned `&T!` for
        // the trait's `&T`.
        let matching = analyze(
            r#"trait P { fn peek(self: &Self) i64; fn bump(self: &Self!) i64; fn t(self: &Self, g: fn(&i64) i64) i64; fn get(self: &Self!) &i64; } struct S { n: i64 } impl P for S { fn peek(self: &S) i64 { ret self.n; } fn bump(self: &S!) i64 { ret self.n; } fn t(self: &S, g: fn(&i64) i64) i64 { ret 0; } fn get(self: &S!) &i64! { ret &self.n!; } }"#,
        );
        assert!(matching.errors.is_empty(), "{:?}", matching.errors);
    }

    #[test]
    fn trait_implementations_must_match_declared_runtime_signatures() {
        let report = analyze(
            r#"
trait Measure { fn value(scale: i32) i64; }
struct Broken { value: i32, }
impl Measure for Broken {
    fn value(self: Broken, scale: str) i32 { ret 0; }
}
"#,
        );
        assert!(report.errors.iter().any(|error| {
            error.code == "S14" && error.message.contains("parameter 2 must be `i32`")
        }));
        assert!(
            report.errors.iter().any(|error| {
                error.code == "S14" && error.message.contains("must return `i64`")
            })
        );

        let missing = analyze(
            r#"
trait Measure { fn value() i64; }
struct Broken { value: i32, }
impl Measure for Broken {}
"#,
        );
        assert!(missing.errors.iter().any(|error| {
            error.code == "S14" && error.message.contains("missing method `value`")
        }));

        let removed_format = analyze(
            r#"
struct Output {}
impl Output {
    @format
    fn writef(self: Output, text: str, ...args: any) void {}
}
"#,
        );
        assert!(
            removed_format.errors.iter().any(|error| error.message.contains("`@format` is removed")),
            "@format is a removed compiler crutch (D-024): {:?}",
            removed_format.errors
        );

        let unsafe_implementation = analyze(
            r#"
trait Action { fn run(self: Self) void; }
struct Worker {}
impl Action for Worker { unsafe fn run(self: Worker) void {} }
fn invoke(action: dyn Action) void { action.run(); }
"#,
        );
        assert!(unsafe_implementation.errors.iter().any(|error| {
            error.code == "S14"
                && error
                    .message
                    .contains("safe in the trait declaration and cannot be implemented as unsafe")
        }));
    }

    #[test]
    fn ffi_attributes_and_c_layout_are_recorded() {
        let report = analyze(
            r#"
type c_char = i8;
type c_int = i32;
@repr(C)
struct Record { tag: c_char, value: c_int, next: *Record, }
@api("native_read") unsafe fn native_read(out: *Record) c_int;
@export("quazi_answer") pub fn answer() c_int { ret 42; }
fn main() void { }
"#,
        );
        assert!(
            report.errors.is_empty(),
            "FFI declarations: {:?}",
            report.errors
        );
        assert_eq!(report.struct_sizes.get("Record"), Some(&16));
        assert_eq!(
            report.struct_field_offsets.get("Record"),
            Some(&vec![
                ("tag".into(), 0),
                ("value".into(), 4),
                ("next".into(), 8)
            ])
        );
        assert_eq!(
            report.exported_symbols.get("answer"),
            Some(&"quazi_answer".to_string())
        );
    }

    #[test]
    fn ffi_rejects_safe_calls_but_accepts_aggregate_by_value() {
        let report = analyze(
            r#"
@repr(C) struct Point { x: i32, y: i32, }
@api unsafe fn consume(point: Point) i32;
fn main() void { consume(Point { x: 1, y: 2 }); }
"#,
        );
        assert!(report.errors.iter().any(|e| e.code == "S11"));
        assert!(!report.errors.iter().any(|e| e.code == "S14"));
    }

    // ── @api ──────────────────────────────────────────────────────────────────

    #[test]
    fn ffi_bare_api_uses_function_name() {
        // @api with no argument is valid; the function name is used as the symbol
        let report = analyze(
            r#"
@api unsafe fn puts(text: *i8) i32;
fn main() void { }
"#,
        );
        assert!(
            report.errors.is_empty(),
            "bare @api should be valid: {:?}",
            report.errors
        );
    }

    #[test]
    fn ffi_api_with_explicit_symbol_is_valid() {
        let report = analyze(
            r#"
@api("write") unsafe fn sys_write(fd: i32, buf: *u8, count: usize) isize;
fn main() void { }
"#,
        );
        assert!(
            report.errors.is_empty(),
            "explicit @api(\"symbol\") should be valid: {:?}",
            report.errors
        );
    }

    #[test]
    fn ffi_api_with_body_is_rejected() {
        let report = analyze(
            r#"
@api("c_func") unsafe fn c_func(x: i32) i32 { ret x; }
fn main() void { }
"#,
        );
        assert!(
            report.errors.iter().any(|e| e.code == "S06"),
            "S06 expected for @api with body: {:?}",
            report.errors
        );
    }

    #[test]
    fn ffi_api_must_be_unsafe() {
        // @api functions are bodyless; calling them without unsafe => S11
        let report = analyze(
            r#"
@api("c_func") unsafe fn c_func(x: i32) i32;
fn main() void {
    var r: i32 = c_func(1);
}
"#,
        );
        assert!(
            report.errors.iter().any(|e| e.code == "S11"),
            "S11 expected when calling @api outside unsafe: {:?}",
            report.errors
        );
    }

    #[test]
    fn ffi_api_call_inside_unsafe_block_is_valid() {
        let report = analyze(
            r#"
@api("c_add") unsafe fn c_add(a: i32, b: i32) i32;
fn main() void {
    var r: i32 = 0;
    unsafe { r = c_add(1, 2); }
}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "calling @api inside unsafe block must be valid: {:?}",
            report.errors
        );
    }

    #[test]
    fn ffi_api_invalid_attribute_arg_rejected() {
        // @api(42) — integer not valid for @api
        let report = analyze(
            r#"
@api(42) unsafe fn bad(x: i32) i32;
fn main() void { }
"#,
        );
        assert!(
            report.errors.iter().any(|e| e.code == "S06"),
            "S06 expected for invalid @api arg: {:?}",
            report.errors
        );
    }

    // ── @export ───────────────────────────────────────────────────────────────

    #[test]
    fn ffi_export_requires_pub() {
        let report = analyze(
            r#"
@export("quazi_fn") fn not_public(x: i32) i32 { ret x; }
fn main() void { }
"#,
        );
        assert!(
            report.errors.iter().any(|e| e.code == "S06"),
            "S06 expected for non-pub @export: {:?}",
            report.errors
        );
    }

    #[test]
    fn ffi_export_requires_body() {
        let report = analyze(
            r#"
@export("quazi_fn") pub unsafe fn no_body(x: i32) i32;
fn main() void { }
"#,
        );
        assert!(
            report.errors.iter().any(|e| e.code == "S06"),
            "S06 expected for bodyless @export: {:?}",
            report.errors
        );
    }

    #[test]
    fn ffi_export_bare_uses_function_name() {
        // Bare @export (no symbol argument) should be valid and use fn name
        let report = analyze(
            r#"
@export pub fn quazi_add(a: i32, b: i32) i32 { ret a + b; }
fn main() void { }
"#,
        );
        assert!(
            report.errors.is_empty(),
            "bare @export should be valid: {:?}",
            report.errors
        );
        assert_eq!(
            report.exported_symbols.get("quazi_add"),
            Some(&"quazi_add".to_string()),
        );
    }

    #[test]
    fn ffi_export_with_explicit_symbol_is_recorded() {
        let report = analyze(
            r#"
@export("my_lib_add") pub fn add(a: i32, b: i32) i32 { ret a + b; }
fn main() void { }
"#,
        );
        assert!(
            report.errors.is_empty(),
            "explicit @export should be valid: {:?}",
            report.errors
        );
        assert_eq!(
            report.exported_symbols.get("add"),
            Some(&"my_lib_add".to_string()),
        );
    }

    #[test]
    fn ffi_export_cannot_combine_with_api() {
        let report = analyze(
            r#"
@api("x") @export("y") pub fn bad(x: i32) i32 { ret x; }
fn main() void { }
"#,
        );
        assert!(
            report.errors.iter().any(|e| e.code == "S06"),
            "S06 expected for @export + @api combination: {:?}",
            report.errors
        );
    }

    #[test]
    fn ffi_syscall_and_api_cannot_be_combined() {
        let report = analyze(
            r#"
@syscall("write") @api("write") unsafe fn bad_write(fd: i32, buf: *u8, n: usize) isize;
fn main() void { }
"#,
        );
        assert!(
            report.errors.iter().any(|e| e.code == "S06"),
            "S06 expected for @syscall + @api: {:?}",
            report.errors
        );
    }

    #[test]
    fn syscall_rejects_unencodable_signatures() {
        let too_many = analyze(
            r#"
@syscall(1) unsafe fn seven(a: usize, b: usize, c: usize, d: usize,
    e: usize, f: usize, g: usize) isize;
"#,
        );
        assert!(
            too_many
                .errors
                .iter()
                .any(|error| { error.code == "S14" && error.message.contains("at most 6") })
        );

        let bad_type = analyze(
            r#"
@syscall(1) unsafe fn floating(value: f64) f64;
"#,
        );
        assert!(
            bad_type
                .errors
                .iter()
                .filter(|error| { error.code == "S14" && error.message.contains("unsupported") })
                .count()
                >= 2
        );
    }

    // ── FFI signature restrictions ────────────────────────────────────────────

    #[test]
    fn ffi_accepts_float_parameter() {
        let report = analyze(
            r#"
@api("c_fn") unsafe fn c_fn(x: f32) f32;
fn main() void { }
"#,
        );
        assert!(
            report.errors.is_empty(),
            "float FFI param: {:?}",
            report.errors
        );
    }

    #[test]
    fn ffi_accepts_float64_return() {
        let report = analyze(
            r#"
@api("get_pi") unsafe fn get_pi() f64;
fn main() void { }
"#,
        );
        assert!(
            report.errors.is_empty(),
            "f64 FFI return: {:?}",
            report.errors
        );
    }

    #[test]
    fn ffi_rejects_str_parameter() {
        let report = analyze(
            r#"
@api("c_fn") unsafe fn c_fn(s: str) void;
fn main() void { }
"#,
        );
        assert!(
            report.errors.iter().any(|e| e.code == "S14"),
            "S14 expected for str FFI param: {:?}",
            report.errors
        );
    }

    #[test]
    fn ffi_rejects_variadic_parameter() {
        let report = analyze(
            r#"
@api("printf") unsafe fn c_printf(fmt: *i8, ...args: i32) i32;
fn main() void { }
"#,
        );
        assert!(
            report.errors.iter().any(|e| e.code == "S14"),
            "S14 expected for variadic FFI: {:?}",
            report.errors
        );
    }

    #[test]
    fn ffi_accepts_stack_parameters_after_six_registers() {
        let report = analyze(
            r#"
@api("too_many") unsafe fn too_many(a: i32, b: i32, c: i32, d: i32, e: i32, f: i32, g: i32) i32;
fn main() void { }
"#,
        );
        assert!(
            report.errors.is_empty(),
            "7+ FFI params: {:?}",
            report.errors
        );
    }

    #[test]
    fn ffi_allows_exactly_six_params() {
        let report = analyze(
            r#"
@api("six_args") unsafe fn six_args(a: i32, b: i32, c: i32, d: i32, e: i32, f: i32) i32;
fn main() void { }
"#,
        );
        assert!(
            report.errors.is_empty(),
            "six params should be allowed: {:?}",
            report.errors
        );
    }

    #[test]
    fn ffi_rejects_generic_api_function() {
        let report = analyze(
            r#"
@api("gen_fn") unsafe fn gen_fn[T](x: i32) i32;
fn main() void { }
"#,
        );
        assert!(
            report.errors.iter().any(|e| e.code == "S14"),
            "S14 expected for generic FFI function: {:?}",
            report.errors
        );
    }

    #[test]
    fn ffi_rejects_generic_export_function() {
        let report = analyze(
            r#"
@export("gen_export") pub fn gen_export[T](x: i32) i32 { ret x; }
fn main() void { }
"#,
        );
        assert!(
            report.errors.iter().any(|e| e.code == "S14"),
            "S14 expected for generic @export: {:?}",
            report.errors
        );
    }

    #[test]
    fn ffi_allows_void_return() {
        let report = analyze(
            r#"
@api("free") unsafe fn c_free(ptr: *u8) void;
fn main() void { }
"#,
        );
        assert!(
            report.errors.is_empty(),
            "void return from FFI should be valid: {:?}",
            report.errors
        );
    }

    #[test]
    fn ffi_allows_bool_parameter_and_return() {
        let report = analyze(
            r#"
@api("c_flag") unsafe fn c_flag(enabled: bool) bool;
fn main() void { }
"#,
        );
        assert!(
            report.errors.is_empty(),
            "bool FFI param/return should be valid: {:?}",
            report.errors
        );
    }

    #[test]
    fn ffi_allows_all_integer_widths() {
        let report = analyze(
            r#"
@api("i8_fn") unsafe fn i8_fn(a: i8) i8;
@api("i16_fn") unsafe fn i16_fn(a: i16) i16;
@api("i32_fn") unsafe fn i32_fn(a: i32) i32;
@api("i64_fn") unsafe fn i64_fn(a: i64) i64;
@api("u8_fn") unsafe fn u8_fn(a: u8) u8;
@api("u16_fn") unsafe fn u16_fn(a: u16) u16;
@api("u32_fn") unsafe fn u32_fn(a: u32) u32;
@api("u64_fn") unsafe fn u64_fn(a: u64) u64;
@api("usize_fn") unsafe fn usize_fn(a: usize) usize;
@api("isize_fn") unsafe fn isize_fn(a: isize) isize;
fn main() void { }
"#,
        );
        assert!(
            report.errors.is_empty(),
            "all integer widths should be valid FFI types: {:?}",
            report.errors
        );
    }

    #[test]
    fn ffi_allows_raw_pointer_parameter() {
        let report = analyze(
            r#"
@api("memcpy") unsafe fn c_memcpy(dst: *u8, src: *u8, n: usize) *u8;
fn main() void { }
"#,
        );
        assert!(
            report.errors.is_empty(),
            "raw pointer FFI params/return should be valid: {:?}",
            report.errors
        );
    }

    #[test]
    fn ffi_type_alias_resolves_for_validation() {
        // Type aliases (like c_int = i32) must be resolved before FFI validation
        let report = analyze(
            r#"
type c_int = i32;
type c_char = i8;
@api("strlen") unsafe fn c_strlen(s: *c_char) usize;
@export("quazi_sum") pub fn qz_sum(a: c_int, b: c_int) c_int { ret a + b; }
fn main() void { }
"#,
        );
        assert!(
            report.errors.is_empty(),
            "type aliases should resolve correctly for FFI: {:?}",
            report.errors
        );
    }

    #[test]
    fn ffi_type_alias_to_float_is_accepted() {
        let report = analyze(
            r#"
type c_float = f32;
@api("c_fn") unsafe fn c_fn(x: c_float) c_float;
fn main() void { }
"#,
        );
        assert!(
            report.errors.is_empty(),
            "float alias in FFI: {:?}",
            report.errors
        );
    }

    // ── @repr(C) ──────────────────────────────────────────────────────────────

    #[test]
    fn ffi_repr_c_basic_layout() {
        // struct { i8, i32 } → size 8 with padding, offsets [0, 4]
        let report = analyze(
            r#"
@repr(C) struct S { a: i8, b: i32, }
fn main() void { }
"#,
        );
        assert!(
            report.errors.is_empty(),
            "basic @repr(C) should be valid: {:?}",
            report.errors
        );
        assert_eq!(report.struct_sizes.get("S"), Some(&8));
        assert_eq!(
            report.struct_field_offsets.get("S"),
            Some(&vec![("a".into(), 0), ("b".into(), 4)])
        );
    }

    #[test]
    fn ffi_repr_c_rejects_generic_struct() {
        let report = analyze(
            r#"
@repr(C) struct Pair[T] { first: i32, second: i32, }
fn main() void { }
"#,
        );
        assert!(
            report.errors.iter().any(|e| e.code == "S14"),
            "S14 expected for generic @repr(C): {:?}",
            report.errors
        );
    }

    #[test]
    fn ffi_repr_c_rejects_str_field() {
        let report = analyze(
            r#"
@repr(C) struct Bad { name: str, value: i32, }
fn main() void { }
"#,
        );
        assert!(
            report.errors.iter().any(|e| e.code == "S14"),
            "S14 expected for str field in @repr(C): {:?}",
            report.errors
        );
    }

    #[test]
    fn ffi_repr_c_accepts_float_fields() {
        let report = analyze(
            r#"
@repr(C) struct Bad { x: f32, y: f32, }
fn main() void { }
"#,
        );
        assert!(
            report.errors.is_empty(),
            "float @repr(C) fields: {:?}",
            report.errors
        );
        assert_eq!(report.struct_sizes.get("Bad"), Some(&8));
    }

    #[test]
    fn ffi_repr_c_pointer_fields_valid() {
        // All fields are raw pointers — valid in @repr(C) phase one
        let report = analyze(
            r#"
@repr(C) struct Node { next: *Node, prev: *Node, data: *u8, }
fn main() void { }
"#,
        );
        assert!(
            report.errors.is_empty(),
            "pointer-only @repr(C) struct should be valid: {:?}",
            report.errors
        );
        // All pointers = 8 bytes each, naturally aligned → size 24, offsets 0,8,16
        assert_eq!(report.struct_sizes.get("Node"), Some(&24));
        assert_eq!(
            report.struct_field_offsets.get("Node"),
            Some(&vec![
                ("next".into(), 0),
                ("prev".into(), 8),
                ("data".into(), 16),
            ])
        );
    }

    #[test]
    fn ffi_repr_c_all_integer_fields_layout() {
        // struct { i8, i8, i16, i32 } → should be 8 bytes total with C layout
        let report = analyze(
            r#"
@repr(C) struct Packed { a: i8, b: i8, c: i16, d: i32, }
fn main() void { }
"#,
        );
        assert!(
            report.errors.is_empty(),
            "all-integer @repr(C) struct: {:?}",
            report.errors
        );
        assert_eq!(report.struct_sizes.get("Packed"), Some(&8));
        assert_eq!(
            report.struct_field_offsets.get("Packed"),
            Some(&vec![
                ("a".into(), 0),
                ("b".into(), 1),
                ("c".into(), 2),
                ("d".into(), 4),
            ])
        );
    }

    #[test]
    fn ffi_repr_wrong_arg_rejected() {
        let report = analyze(
            r#"
@repr(Rust) struct Bad { x: i32, }
fn main() void { }
"#,
        );
        assert!(
            report.errors.iter().any(|e| e.code == "S14"),
            "S14 expected for @repr(Rust): {:?}",
            report.errors
        );
    }

    // ── @opaque ───────────────────────────────────────────────────────────────

    #[test]
    fn ffi_opaque_empty_struct_valid() {
        let report = analyze(
            r#"
@opaque pub struct sqlite3 {}
fn main() void { }
"#,
        );
        assert!(
            report.errors.is_empty(),
            "empty @opaque struct should be valid: {:?}",
            report.errors
        );
    }

    #[test]
    fn ffi_opaque_with_fields_rejected() {
        let report = analyze(
            r#"
@opaque pub struct Bad { x: i32, }
fn main() void { }
"#,
        );
        assert!(
            report.errors.iter().any(|e| e.code == "S14"),
            "S14 expected for non-empty @opaque: {:?}",
            report.errors
        );
    }

    #[test]
    fn ffi_opaque_generic_rejected() {
        let report = analyze(
            r#"
@opaque pub struct GenHandle[T] {}
fn main() void { }
"#,
        );
        assert!(
            report.errors.iter().any(|e| e.code == "S14"),
            "S14 expected for generic @opaque: {:?}",
            report.errors
        );
    }

    #[test]
    fn ffi_opaque_used_as_pointer_param() {
        // @opaque types should be usable as raw-pointer FFI params
        let report = analyze(
            r#"
@opaque pub struct sqlite3 {}
@api("sqlite3_close") unsafe fn sqlite3_close(db: *sqlite3) i32;
fn main() void { }
"#,
        );
        assert!(
            report.errors.is_empty(),
            "@opaque pointer param should be valid: {:?}",
            report.errors
        );
    }

    #[test]
    fn ffi_opaque_double_pointer_param_via_double_star() {
        // sqlite3_open uses **sqlite3 — double pointer via StarStar token is now
        // supported: the parser treats **T as *(*T).
        let report = analyze(
            r#"
@opaque pub struct sqlite3 {}
@api("sqlite3_open") unsafe fn sqlite3_open(filename: *i8, database: **sqlite3) i32;
fn main() void { }
"#,
        );
        assert!(
            report.errors.is_empty(),
            "**opaque param should be valid after StarStar parser fix: {:?}",
            report.errors
        );
    }

    #[test]
    fn ffi_double_star_parses_as_nested_pointer() {
        // Verify that **T parses as RawPtr { inner: RawPtr { inner: T } } without
        // a panic. The semantic check then accepts *(*T) as a valid FFI type.
        let report = analyze(
            r#"
@api("f") unsafe fn f(p: **i32) **i32;
fn main() void { }
"#,
        );
        assert!(
            report.errors.is_empty(),
            "**T should parse and be a valid FFI type after fix: {:?}",
            report.errors
        );
    }

    // ── @repr(C) struct through pointer in FFI ────────────────────────────────

    #[test]
    fn ffi_repr_c_struct_through_pointer_is_valid() {
        let report = analyze(
            r#"
@repr(C) struct Record { tag: i8, value: i32, }
@api("read_record") unsafe fn read_record(r: *Record) i32;
fn main() void { }
"#,
        );
        assert!(
            report.errors.is_empty(),
            "@repr(C) struct through pointer should be a valid FFI param: {:?}",
            report.errors
        );
    }

    #[test]
    fn ffi_repr_c_struct_by_value_is_accepted() {
        let report = analyze(
            r#"
@repr(C) struct Vec2 { x: i32, y: i32, }
@api("use_vec") unsafe fn use_vec(v: Vec2) i32;
fn main() void { }
"#,
        );
        assert!(
            report.errors.is_empty(),
            "@repr(C) by value: {:?}",
            report.errors
        );
    }

    #[test]
    fn ffi_repr_c_struct_return_by_value_is_accepted() {
        let report = analyze(
            r#"
@repr(C) struct Vec2 { x: i32, y: i32, }
@api("make_vec") unsafe fn make_vec() Vec2;
fn main() void { }
"#,
        );
        assert!(
            report.errors.is_empty(),
            "@repr(C) return: {:?}",
            report.errors
        );
    }

    // ── nullptr ───────────────────────────────────────────────────────────────

    #[test]
    fn ffi_nullptr_usage_valid() {
        let report = analyze(
            r#"
pub unsafe fn nullptr[T]() *T { ret 0; }
@opaque pub struct Ctx {}
fn main() void {
    unsafe {
        var p: *Ctx = nullptr[Ctx]();
    }
}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "nullptr[T]() should be usable: {:?}",
            report.errors
        );
    }

    // ── @export symbol recording ──────────────────────────────────────────────

    #[test]
    fn ffi_multiple_exports_all_recorded() {
        let report = analyze(
            r#"
@export("quazi_add") pub fn add(a: i32, b: i32) i32 { ret a + b; }
@export("quazi_sub") pub fn sub(a: i32, b: i32) i32 { ret a - b; }
@export("quazi_mul") pub fn mul(a: i32, b: i32) i32 { ret a * b; }
fn main() void { }
"#,
        );
        assert!(
            report.errors.is_empty(),
            "multiple exports should all be valid: {:?}",
            report.errors
        );
        assert_eq!(
            report.exported_symbols.get("add"),
            Some(&"quazi_add".to_string())
        );
        assert_eq!(
            report.exported_symbols.get("sub"),
            Some(&"quazi_sub".to_string())
        );
        assert_eq!(
            report.exported_symbols.get("mul"),
            Some(&"quazi_mul".to_string())
        );
    }

    #[test]
    fn ffi_export_pointer_return_valid() {
        // @export does not exempt from S12: a raw-pointer return still requires
        // `unsafe fn` on the Quazi side. The exported symbol is recorded correctly.
        let report = analyze(
            r#"
@export("quazi_buf") pub unsafe fn get_buf() *u8 { ret 0; }
fn main() void { }
"#,
        );
        assert!(
            report.errors.is_empty(),
            "pointer-returning @export with unsafe fn should be valid: {:?}",
            report.errors
        );
        assert_eq!(
            report.exported_symbols.get("get_buf"),
            Some(&"quazi_buf".to_string())
        );
    }

    // ── Calling @api inside unsafe fn ────────────────────────────────────────

    #[test]
    fn ffi_api_callable_inside_unsafe_fn() {
        let report = analyze(
            r#"
@api("c_work") unsafe fn c_work(x: i32) i32;
unsafe fn do_work(x: i32) i32 {
    ret c_work(x);
}
fn main() void { }
"#,
        );
        assert!(
            report.errors.is_empty(),
            "@api callable from unsafe fn: {:?}",
            report.errors
        );
    }

    #[test]
    fn ffi_foreign_global_supports_unsafe_reads_and_writes() {
        let report = analyze(
            r#"
@api("native_counter") pub var counter: i32;
fn main() i32 {
    var result: i32 = 0;
    unsafe {
        counter += 1;
        result = counter;
    }
    ret result;
}
"#,
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        let global = report.foreign_globals.get("counter").unwrap();
        assert_eq!(global.symbol, "native_counter");
        assert!(matches!(global.ty, crate::parser::ast::TypeKind::Int32));
    }

    #[test]
    fn ffi_foreign_global_requires_api_and_unsafe_access() {
        let report = analyze(
            r#"
var missing_api: i32;
@api("native_counter") var counter: i32;
fn main() i32 {
    counter = 1;
    ret counter;
}
"#,
        );
        assert!(report.errors.iter().any(|error| {
            error.code == "S14" && error.message.contains("requires exactly one @api")
        }));
        assert!(
            report
                .errors
                .iter()
                .any(|error| { error.code == "S11" && error.message.contains("foreign global") })
        );
    }

    // ── S14 from export, not just @api ────────────────────────────────────────

    #[test]
    fn ffi_export_with_float_param_accepted() {
        let report = analyze(
            r#"
@export("quazi_fn") pub fn qz_fn(x: f64) i32 { ret 0; }
fn main() void { }
"#,
        );
        assert!(
            report.errors.is_empty(),
            "float @export param: {:?}",
            report.errors
        );
    }

    #[test]
    fn ffi_export_with_str_return_rejected() {
        let report = analyze(
            r#"
@export("quazi_fn") pub fn qz_fn() str { ret "hello"; }
fn main() void { }
"#,
        );
        assert!(
            report.errors.iter().any(|e| e.code == "S14"),
            "S14 expected for str return in @export: {:?}",
            report.errors
        );
    }

    // ── repr(C) layout: tail padding ─────────────────────────────────────────

    #[test]
    fn ffi_repr_c_tail_padding_applied() {
        // struct { i32, i8 } → size should be 8 (tail padding to i32 align)
        let report = analyze(
            r#"
@repr(C) struct TailPad { x: i32, y: i8, }
fn main() void { }
"#,
        );
        assert!(
            report.errors.is_empty(),
            "tail-padded @repr(C) should be valid: {:?}",
            report.errors
        );
        assert_eq!(report.struct_sizes.get("TailPad"), Some(&8));
        assert_eq!(
            report.struct_field_offsets.get("TailPad"),
            Some(&vec![("x".into(), 0), ("y".into(), 4)])
        );
    }

    #[test]
    fn ffi_repr_c_single_pointer_field() {
        let report = analyze(
            r#"
@repr(C) struct Handle { ptr: *u8, }
fn main() void { }
"#,
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.struct_sizes.get("Handle"), Some(&8));
        assert_eq!(
            report.struct_field_offsets.get("Handle"),
            Some(&vec![("ptr".into(), 0)])
        );
    }
    // ── C variadics: bare `...` in @api ──────────────────────────────────────

    #[test]
    fn ffi_c_variadic_bare_dots_accepted() {
        let report = analyze(
            r#"
@api("printf") unsafe fn c_printf(fmt: *i8, ...) i32;
unsafe fn caller() i32 {
    ret c_printf(0, 1 as i32, 2 as i32);
}
fn main() void { }
"#,
        );
        assert!(
            report.errors.is_empty(),
            "bare `...` in @api should be accepted: {:?}",
            report.errors
        );
    }

    #[test]
    fn ffi_c_variadic_quazi_style_rejected_in_api() {
        let report = analyze(
            r#"
@api("printf") unsafe fn c_printf(fmt: *i8, ...args: i32) i32;
fn main() void { }
"#,
        );
        assert!(
            report.errors.iter().any(|e| e.code == "S14"),
            "Quazi-style variadic in @api should be rejected with S14: {:?}",
            report.errors
        );
    }

    #[test]
    fn ffi_c_variadic_rejects_non_c_extra_argument() {
        let report = analyze(
            r#"
@api("printf") unsafe fn c_printf(fmt: *i8, ...) i32;
unsafe fn caller() i32 { ret c_printf(0, "not a C string pointer"); }
fn main() void { }
"#,
        );
        assert!(
            report.errors.iter().any(|error| error.code == "S14"),
            "C variadic extras need a concrete C ABI type: {:?}",
            report.errors
        );
    }

    #[test]
    fn ffi_repr_c_empty_struct_is_rejected() {
        let report = analyze(
            r#"
@repr(C) struct Empty { }
fn main() void { }
"#,
        );
        assert!(
            report.errors.iter().any(|error| error.code == "S14"),
            "portable C layout cannot represent an empty struct: {:?}",
            report.errors
        );
    }

    #[test]
    fn byte_strings_have_length_index_and_pointer_methods() {
        let report = analyze(
            r#"
fn main() void {
    var value: bytes = b"A\xFF\0";
    var length: usize = value.len();
    var byte: u8 = value[1];
    var pointer: *u8 = value.as_ptr();
}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "byte-string operations should typecheck: {:?}",
            report.errors
        );
    }

    #[test]
    fn exclusive_field_receivers_require_real_value_slots() {
        for field in ["value: i32", "value: i64:3"] {
            let source = format!(
                "@repr(C) struct Owner {{ {field} }} \
                 impl i32 {{ fn bump(self: &i32!) void {{ *self += 1; }} }} \
                 impl i64 {{ fn bump(self: &i64!) void {{ *self += 1; }} }} \
                 fn main() void {{ var owner = Owner {{ value: 1 }}; (owner.value).bump(); }}"
            );
            let report = analyze(&source);
            assert!(
                report.errors.iter().any(|error| {
                    error.code == "S14" && error.message.contains("value-slot storage")
                }),
                "{field}: {:?}",
                report.errors
            );
        }
    }

    #[test]
    fn ffi_union_packed_alignment_and_bitfield_layouts_are_recorded() {
        let report = analyze(
            r#"
@repr(C) union Number { integer: i32, decimal: f64 }
@repr(C, packed, align=8) struct Header { tag: u8, value: u32 }
@repr(C) struct Flags { low: u32:3, high: u32:5, tail: u16:4 }

fn main() void {
    var number = Number { integer: 7 };
    unsafe {
        var value: i32 = number.integer;
        number.decimal = 1.0;
    }
}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "aggregate layouts: {:?}",
            report.errors
        );
        assert!(report.repr_c_unions.contains("Number"));
        assert_eq!(report.struct_sizes.get("Number"), Some(&8));
        assert_eq!(
            report.struct_field_offsets.get("Header"),
            Some(&vec![("tag".to_string(), 0), ("value".to_string(), 1),])
        );
        assert_eq!(report.struct_sizes.get("Header"), Some(&8));
        assert_eq!(report.struct_alignments.get("Header"), Some(&8));
        let flags = report.bit_field_layouts.get("Flags").unwrap();
        assert_eq!(flags["low"].bit_offset, 0);
        assert_eq!(flags["high"].bit_offset, 3);
        assert_eq!(flags["tail"].byte_offset, 4);
        assert_eq!(report.struct_sizes.get("Flags"), Some(&8));
    }

    #[test]
    fn ffi_c_function_pointer_alias_accepts_exports_and_is_unsafe_to_call() {
        let report = analyze(
            r#"
@repr(C) pub type CompareFn = fn(*u8, *u8) i32;

@export("compare_bytes")
pub unsafe fn compare_bytes(left: *u8, right: *u8) i32 { ret 0; }

@api("get_compare") unsafe fn get_compare() CompareFn;
@api("set_compare") unsafe fn set_compare(callback: CompareFn);

fn main() void {
    unsafe {
        var local: CompareFn = compare_bytes;
        set_compare(local);
        var foreign: CompareFn = get_compare();
        foreign(0, 0);
    }
}
"#,
        );
        assert!(report.errors.is_empty(), "C callbacks: {:?}", report.errors);

        let unsafe_call = analyze(
            r#"
@repr(C) type Callback = fn(i32) i32;
fn invoke(callback: Callback) i32 { ret callback(1); }
fn main() void { }
"#,
        );
        assert!(
            unsafe_call
                .errors
                .iter()
                .any(|error| { error.message.contains("C function pointer requires unsafe") })
        );
    }

    #[test]
    fn ffi_c_function_pointer_rejects_non_exported_function_coercion() {
        let report = analyze(
            r#"
@repr(C) type Callback = fn(i32) i32;
fn ordinary(value: i32) i32 { ret value; }
fn main() void { var callback: Callback = ordinary; }
"#,
        );
        assert!(
            report
                .errors
                .iter()
                .any(|error| { error.message.contains("type mismatch") })
        );
    }

    #[test]
    fn ffi_c_function_pointer_address_cast_requires_unsafe() {
        let safe = analyze(
            r#"
@repr(C) type Callback = fn(i32) i32;
fn cast(address: usize) Callback { ret address as Callback; }
"#,
        );
        assert!(safe.errors.iter().any(|error| error.code == "S11"));

        let unsafe_cast = analyze(
            r#"
@repr(C) type Callback = fn(i32) i32;
unsafe fn cast(address: usize) Callback { ret address as Callback; }
"#,
        );
        assert!(
            unsafe_cast.errors.is_empty(),
            "unsafe callback cast: {:?}",
            unsafe_cast.errors
        );
    }

    #[test]
    fn numeric_casts_cross_integer_and_float_families_except_f16() {
        let report = analyze(
            r#"
fn main() i32 {
    const ratio: f64 = 3 as f64;
    const count: i32 = 3.0 as i32;
    const single: f32 = count as f32;
    const index: usize = single as usize;
    const half: f16 = 1 as f16;
    ret 0;
}
"#,
        );
        let invalid: Vec<_> = report
            .errors
            .iter()
            .filter(|error| error.code == "S06" && error.message.contains("invalid cast"))
            .collect();
        assert_eq!(invalid.len(), 1, "numeric casts: {:?}", report.errors);
        assert!(invalid[0].message.contains("f16"), "{:?}", invalid);
    }

    #[test]
    fn constant_numeric_casts_fold_like_the_runtime_lowering() {
        let cast = |value, source: TypeKind, target: TypeKind| {
            Analyzer::const_numeric_cast(value, &source, &target)
        };
        assert_eq!(
            cast(ConstValue::Int(300), TypeKind::Int64, TypeKind::Uint8),
            Some(ConstValue::Int(44))
        );
        assert_eq!(
            cast(ConstValue::Int(200), TypeKind::Int64, TypeKind::Int8),
            Some(ConstValue::Int(-56))
        );
        assert_eq!(
            cast(ConstValue::Int(-1), TypeKind::Uint64, TypeKind::Float64),
            Some(ConstValue::Float(18446744073709551615.0))
        );
        assert_eq!(
            cast(ConstValue::Float(-1e20), TypeKind::Float64, TypeKind::Int32),
            Some(ConstValue::Int(i32::MIN as i64))
        );
        assert_eq!(
            cast(ConstValue::Float(f64::NAN), TypeKind::Float64, TypeKind::Uint64),
            Some(ConstValue::Int(0))
        );
        assert_eq!(
            cast(ConstValue::Float(0.1), TypeKind::Float64, TypeKind::Float32),
            Some(ConstValue::Float(0.1_f32 as f64))
        );
    }

    #[test]
    fn ffi_flexible_array_is_final_pointer_only_and_has_zero_size_contribution() {
        let report = analyze(
            r#"
@repr(C) struct Packet { length: u32, data: [u8; ..] }
@api("consume") unsafe fn consume(packet: *Packet);
unsafe fn first(packet: *Packet) u8 { ret (*packet).data[0]; }
fn main() void { }
"#,
        );
        assert!(
            report.errors.is_empty(),
            "flexible array layout: {:?}",
            report.errors
        );
        assert_eq!(report.struct_sizes.get("Packet"), Some(&4));
        assert_eq!(
            report.struct_field_offsets.get("Packet"),
            Some(&vec![("length".to_string(), 0), ("data".to_string(), 4),])
        );

        let by_value = analyze(
            r#"
@repr(C) struct Packet { length: u32, data: [u8; ..] }
@api("consume") unsafe fn consume(packet: Packet);
fn main() void { }
"#,
        );
        assert!(
            by_value
                .errors
                .iter()
                .any(|error| { error.message.contains("unsupported C ABI type") })
        );
    }

    #[test]
    fn str_operations_without_prelude_are_rejected() {
        // `std = false` omits the prelude that defines `str[i]` (a Rune),
        // slicing and the `str` methods; they compiled into garbage reads.
        let report = analyze(
            r#"
fn main() i32 {
    const s: str = "Hello";
    const c = s[1];
    const v = s[1:3];
    const n = s.frobnicate();
    const byte: u8 = 7;
    const b = byte[0];
    0
}
"#,
        );
        let messages: Vec<&str> = report.errors.iter().map(|error| error.message.as_str()).collect();
        assert!(messages.iter().any(|m| m.starts_with("`str` cannot be indexed; `str` operations come from the prelude")), "{messages:?}");
        assert!(messages.iter().any(|m| m.starts_with("`str` cannot be sliced")), "{messages:?}");
        assert!(messages.iter().any(|m| m.starts_with("no method `frobnicate` on type `str`")), "{messages:?}");
        assert!(messages.iter().any(|m| m.starts_with("`u8` cannot be indexed")), "{messages:?}");
        let len = analyze("fn main() i32 { const s: str = \"Hi\"; ret s.len() as i32; }");
        assert!(len.errors.is_empty(), "{:?}", len.errors);
    }

    #[test]
    fn structs_without_index_cannot_be_indexed() {
        // Plan C20cy: `p[0]` on a struct or enum without `impl Index` was
        // typed unknown and compiled into a garbage read.
        let report = analyze(
            r#"
struct P { x: i64 }
enum E { A, B }
fn main() i32 {
    const p = P { x: 1 };
    const e = E.A;
    const a = p[0];
    const b = e[1];
    0
}
"#,
        );
        let messages: Vec<&str> = report.errors.iter().map(|error| error.message.as_str()).collect();
        assert!(messages.iter().any(|m| m.starts_with("`P` cannot be indexed: it does not implement `Index`")), "{messages:?}");
        assert!(messages.iter().any(|m| m.starts_with("`E` cannot be indexed")), "{messages:?}");
    }

    #[test]
    fn ffi_functions_may_return_never() {
        let report = analyze(
            r#"
@api("abort") unsafe fn abort() !;
@export pub fn fail(code: i32) ! { unsafe { abort(); } }
fn stop() ! { unsafe { abort(); } }
fn main() i32 { stop(); }
"#,
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);
    }

    #[test]
    fn byte_strings_are_immutable() {
        let report = analyze(
            r#"
fn main() void {
    var value = b"abc";
    value[0] = 1;
}
"#,
        );
        assert!(
            report
                .errors
                .iter()
                .any(|error| error.message.contains("byte strings are immutable")),
            "byte-string writes should be rejected: {:?}",
            report.errors
        );
    }

    #[test]
    fn builtin_indexing_rejects_wrong_arity_and_constant_out_of_bounds() {
        let multiple = analyze(
            r#"
fn main() void {
    var values = [1, 2, 3];
    var value = values[0, 1];
}
"#,
        );
        assert!(
            multiple.errors.iter().any(|error| {
                error.code == "S06" && error.message.contains("exactly one index")
            })
        );

        for source in [
            r#"fn main() void { var values = [1, 2, 3]; var value = values[-1]; }"#,
            r#"fn main() void { var values = [1, 2, 3]; var value = values[3]; }"#,
            r#"fn main() void { var value = b"abc"[3]; }"#,
            r#"fn main() void { var values = [1, 2, 3]; values[3] = 4; }"#,
        ] {
            let report = analyze(source);
            assert!(
                report.errors.iter().any(|error| {
                    error.code == "S06" && error.message.contains("out of bounds")
                }),
                "constant out-of-bounds index should be rejected: {:?}",
                report.errors
            );
        }
        let multiple_write =
            analyze("fn main() void { var values = [1, 2, 3]; values[0, 1] = 4; }");
        assert!(
            multiple_write.errors.iter().any(|error| {
                error.code == "S06" && error.message.contains("exactly one index")
            })
        );

        let wrong_value =
            analyze("fn main() void { var values = [1, 2, 3]; values[0] = \"wrong\"; }");
        assert!(
            wrong_value.errors.iter().any(|error| {
                error.code == "S01" && error.message.contains("indexed assignment")
            })
        );
    }

    #[test]
    fn generic_array_assignment_records_the_setter_monomorphization() {
        let report = analyze(
            r#"
trait Index[I, O] { fn index(i: I) O; }
struct Array[T] { value: T, }
impl Index[usize, T] for Array[T] {
    fn index(self: Array[T], i: usize) T { ret self.value; }
}
impl Array[T] {
    fn set(self: &Array[T]!, i: usize, value: T) void { ret; }
}
fn main() void {
    var values: Array[i32] = Array { value: 1 };
    values[0] = 2;
}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "array setter: {:?}",
            report.errors
        );
        assert!(report.monomorphizations.iter().any(|mono| {
            mono.fn_name == "Array.set" && mono.mangled_name.contains("Array.set")
        }));
    }

    #[test]
    fn array_receivers_distinguish_shared_queries_from_exclusive_updates() {
        let valid = analyze(
            r#"
trait Index[I, O] { fn index(i: I) O; }
struct Array[T] { value: T, ptr: *u8, }
@intrinsic("quazi.array.load") unsafe fn load[T](base: *u8, index: usize) T;

impl Array[T] {
    fn get(self: &Array[T], i: usize) T { unsafe { ret load(self.ptr, i); } }
    fn len(self: &Array[T]) usize { ret 1; }
    fn is_empty(self: &Array[T]) bool { ret false; }
    unsafe fn as_ptr(self: &Array[T]) *T { ret self.ptr as *T; }
    fn push(self: &Array[T]!, value: T) void {}
    fn set(self: &Array[T]!, i: usize, value: T) void {}
}

impl Index[usize, T] for Array[T] {
    fn index(self: Array[T], i: usize) T { ret self.get(i); }
}

fn main() void {
    const view: Array[i32] = Array { value: 1, ptr: 0 };
    const first: i32 = view.get(0);
    const count: usize = view.len();
    const empty: bool = view.is_empty();
    unsafe { const data: *i32 = view.as_ptr(); }

    var values: Array[i32] = Array { value: 1, ptr: 0 };
    values.push(2);
    values.set(0, 3);
    values[0] = 4;

    var shared: &Array[i32] = &values;
    const shared_first: i32 = shared.get(0);
    const shared_count: usize = shared.len();
    const shared_empty: bool = shared.is_empty();
    unsafe { const shared_data: *i32 = shared.as_ptr(); }
}
"#,
        );
        assert!(
            valid.errors.is_empty(),
            "valid array receivers: {:?}",
            valid.errors
        );

        for source in [
            "const values: Array[i32] = Array { value: 1 }; values.push(2);",
            "const values: Array[i32] = Array { value: 1 }; values.set(0, 2);",
            "const values: Array[i32] = Array { value: 1 }; values[0] = 2;",
            "var values: Array[i32] = Array { value: 1 }; var shared: &Array[i32] = &values; shared.push(2);",
        ] {
            let report = analyze(&format!(
                "trait Index[I, O] {{ fn index(i: I) O; }} struct Array[T] {{ value: T, }} impl Array[T] {{ fn set(self: &Array[T]!, i: usize, value: T) void {{}} fn push(self: &Array[T]!, value: T) void {{}} }} impl Index[usize, T] for Array[T] {{ fn index(self: Array[T], i: usize) T {{ ret self.value; }} }} fn main() void {{ {source} }}"
            ));
            assert!(
                report.errors.iter().any(|error| error.code == "S07"),
                "exclusive Array update accepted: {source}\n{:?}",
                report.errors
            );
        }

        for operation in [
            "holder.items.push(2);",
            "holder.items.set(0, 2);",
            "holder.items[0] = 2;",
        ] {
            let report = analyze(&format!(
                "trait Index[I, O] {{ fn index(i: I) O; }} struct Array[T] {{ value: T, }} struct Holder {{ const items: Array[i32], }} impl Array[T] {{ fn set(self: &Array[T]!, i: usize, value: T) void {{}} fn push(self: &Array[T]!, value: T) void {{}} }} impl Index[usize, T] for Array[T] {{ fn index(self: Array[T], i: usize) T {{ ret self.value; }} }} fn main() void {{ var holder: Holder = Holder {{ items: Array {{ value: 1 }} }}; {operation} }}"
            ));
            assert!(
                report.errors.iter().any(|error| error.code == "S07"),
                "exclusive Array update through a const field was accepted: {operation}\n{:?}",
                report.errors
            );
        }

        let exclusive_view = analyze(
            r#"
trait Index[I, O] { fn index(i: I) O; }
struct Array[T] { value: T, }
struct Holder { const items: Array[i32], }
impl Array[T] {
    fn push(self: &Array[T]!, value: T) void {}
}
fn main() void {
    var holder: Holder = Holder { items: Array { value: 1 } };
    var exclusive: &Holder! = &holder!;
    exclusive.items.push(2);
}
"#,
        );
        assert!(
            exclusive_view
                .errors
                .iter()
                .any(|error| error.code == "S07"),
            "exclusive aggregate view allowed a const field update: {:?}",
            exclusive_view.errors
        );
    }

    #[test]
    fn string_observers_and_transformations_accept_shared_views() {
        let report = analyze(
            r#"
struct String { data: str, len: usize, }

impl String {
    fn len(self: &String) usize { ret self.len; }
    fn as_str(self: &String) str { ret self.data; }
    fn reverse(self: &String) String { ret String { data: self.data, len: self.len }; }
    fn parse_i32(self: &String) Result[i32, ParseError] { ret parse_text(self.data); }
}

// No prelude here: `str` has no methods, so parsing goes through a function.
fn parse_text(text: str) Result[i32, ParseError] { ret parse_text(text); }

fn main() void {
    var value: String = String { data: "42", len: 2 };
    var view: &String = &value;
    const count: usize = view.len();
    const text: str = view.as_str();
    const reversed: String = view.reverse();
    const parsed: Result[i32, ParseError] = view.parse_i32();
}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "shared String view rejected observers: {:?}",
            report.errors
        );
    }

    #[test]
    fn generic_specialization_inherits_ordinary_call_dependencies() {
        let report = analyze(
            r#"
fn helper() void { ret; }

struct Bucket[T] { value: T, }

impl Bucket[T] {
    fn new() Bucket[T] { ret Bucket { value: 0 }; }
    fn touch(self: Bucket[T]) void { helper(); }
}

fn main() void {
    var bucket: Bucket[i32] = Bucket.new();
    bucket.touch();
}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "generic dependency test: {:?}",
            report.errors
        );
        assert!(
            report
                .dependency_graph
                .calls_from
                .get("Bucket.touch<i32>")
                .is_some_and(|targets| targets.iter().any(|target| target == "helper"))
        );
    }

    #[test]
    fn each_generic_specialization_inherits_an_existing_callee_edge() {
        let report = analyze(
            r#"
fn leaf[T](value: T) void { ret; }
fn live[T](value: T) void { leaf[T](value); }
fn dead[T](value: T) void { leaf[T](value); }

fn main() void { live[i32](1); }
fn unused() void { dead[i32](1); }
"#,
        );
        assert!(
            report.errors.is_empty(),
            "generic dependency test: {:?}",
            report.errors
        );
        assert!(
            report
                .dependency_graph
                .calls_from
                .get("live<i32>")
                .is_some_and(|targets| targets.iter().any(|target| target == "leaf<i32>"))
        );
    }

    #[test]
    fn builtin_indexing_accepts_boundary_constants() {
        let report = analyze(
            r#"
fn main() void {
    var values = [1, 2, 3];
    var first = values[0];
    var last = values[2];
    var byte = b"abc"[2];
}
"#,
        );
        assert!(
            report.errors.is_empty(),
            "valid indices: {:?}",
            report.errors
        );
    }

    #[test]
    fn fixed_arrays_cross_the_function_abi_by_value() {
        let parameter = analyze("fn read(values: [i64; 3]) i64 { ret values[0]; }");
        assert!(
            parameter.errors.is_empty(),
            "fixed-array parameter should be accepted: {:?}",
            parameter.errors
        );

        let returned = analyze("fn make() [i64; 3] { ret [1, 2, 3]; }");
        assert!(
            returned.errors.is_empty(),
            "fixed-array return should be accepted: {:?}",
            returned.errors
        );

        let empty = analyze("fn make() [i64; 0] { ret []; }");
        assert!(
            empty.errors.is_empty(),
            "empty fixed-array return should be accepted: {:?}",
            empty.errors
        );
    }

    #[test]
    fn test_attribute_requires_a_zero_argument_void_function() {
        let valid = analyze("@test fn works() void { ret; }");
        assert!(valid.errors.is_empty(), "valid test: {:?}", valid.errors);
        assert_eq!(valid.test_functions, ["works"]);

        let invalid = analyze("@test fn wrong(value: i32) i32 { ret value; }");
        assert!(invalid.errors.iter().any(|error| {
            error
                .message
                .contains("must have signature `fn wrong() void`")
        }));

        let reserved = analyze("@test fn main() void { ret; }");
        assert!(
            reserved
                .errors
                .iter()
                .any(|error| error.message.contains("reserved for the test harness"))
        );
    }

    #[test]
    fn removed_source_configuration_attributes_point_to_manifest_fields() {
        for (attribute, field) in [
            ("no_std", "package.std"),
            ("no_crash", "package.crash_handler"),
            ("no_mangle", "package.mangling"),
            ("no_mangling", "package.mangling"),
        ] {
            let report = analyze(&format!("@{attribute} fn main() void {{ ret; }}"));
            assert!(
                report
                    .errors
                    .iter()
                    .any(|error| error.message.contains(field))
            );
        }
    }

    #[test]
    fn diverging_first_arm_or_element_does_not_give_never_type() {
        let match_fn = analyze(
            r#"
            fn die() ! { loop {} }
            fn clear(s: &i64!) usize { *s = 0; ret 0; }
            fn lend(h: fn(&i64) usize) usize { const x: i64 = 1; ret h(&x); }
            fn main() void {
                const c: i64 = 1;
                const h = match c { 0: die(), _: clear };
                const r = lend(h);
            }
            "#,
        );
        assert!(
            match_fn.errors.iter().any(|error| error.code == "S08"),
            "diverging first match arm hid fn type: {:?}",
            match_fn.errors
        );

        let if_int = analyze(
            r#"
            fn die() ! { loop {} }
            fn main() void {
                const c: i64 = 1;
                const b = if c == 0 { die() } else { 12345 };
                const s: str = b;
            }
            "#,
        );
        assert!(
            if_int.errors.iter().any(|error| error.code == "S01"),
            "diverging first if branch hid int type: {:?}",
            if_int.errors
        );

        let arr_elem = analyze(
            r#"
            fn die() ! { loop {} }
            fn main() void {
                const a = [die(), 6];
                const s: str = a[1];
            }
            "#,
        );
        assert!(
            arr_elem.errors.iter().any(|error| error.code == "S01"),
            "diverging first array element hid element type: {:?}",
            arr_elem.errors
        );
    }

    #[test]
    fn associated_calls_validate_and_type_check_named_arguments() {
        let shared_to_mut = analyze(
            r#"
            struct W { n: i64 }
            impl W { fn add(a: &i64!, b: i64) i64 { *a = *a + b; ret *a; } }
            fn main() void { const k: i64 = 5; const r = W.add(b=2, a=&k); }
            "#,
        );
        assert!(
            shared_to_mut.errors.iter().any(|error| error.code == "S08"),
            "associated named arg passed &i64 to &i64!: {:?}",
            shared_to_mut.errors
        );

        let unknown = analyze(
            r#"
            struct W { n: i64 }
            impl W { fn add(a: i64, b: i64) i64 { ret a + b; } }
            fn main() void { const r = W.add(c=1, a=2); }
            "#,
        );
        assert!(
            unknown.errors.iter().any(|error| error.code == "S09" && error.message.contains("unknown parameter name")),
            "associated unknown named arg was accepted: {:?}",
            unknown.errors
        );

        let duplicate = analyze(
            r#"
            struct W { n: i64 }
            impl W { fn add(a: i64, b: i64) i64 { ret a + b; } }
            fn main() void { const r = W.add(a=1, a=2); }
            "#,
        );
        assert!(
            duplicate.errors.iter().any(|error| error.code == "S09" && error.message.contains("duplicate named argument")),
            "associated duplicate named arg was accepted: {:?}",
            duplicate.errors
        );

        let conflict = analyze(
            r#"
            struct W { n: i64 }
            impl W { fn m(self: &W, a: i64, b: i64) i64 { ret self.n + a + b; } }
            fn main() void { const w = W { n: 1 }; const r = W.m(&w, 2, a=3); }
            "#,
        );
        assert!(
            conflict.errors.iter().any(|error| error.code == "S09" && error.message.contains("conflicts with positional argument")),
            "associated positional/named conflict was accepted: {:?}",
            conflict.errors
        );

        let valid_receiver = analyze(
            r#"
            struct W { n: i64 }
            impl W {
                fn m(self: &W, a: i64, b: Option[i64]) i64 { ret self.n + a + match b { Some(v): v, None: 0 }; }
                fn apply(self: &W, a: i64, f: fn(i64) i64) i64 { ret f(self.n + a); }
            }
            fn main() void {
                const w = W { n: 1 };
                const r = W.m(&w, b=None, a=2);
                const q = W.apply(&w, f=|x| x + 10, a=3);
            }
            "#,
        );
        assert!(
            valid_receiver.errors.is_empty(),
            "valid receiver-qualified named call was rejected: {:?}",
            valid_receiver.errors
        );
    }

    #[test]
    fn bare_match_binding_behind_reference_requires_copy() {
        let non_copy_struct = analyze(
            r#"
            struct S { x: i64 }
            fn main() void {
                const v = S { x: 1 };
                const p = match &v { p: p };
            }
            "#,
        );
        assert!(
            non_copy_struct.errors.iter().any(|error| error.code == "S10"),
            "bare match binding of &S copied non-Copy struct: {:?}",
            non_copy_struct.errors
        );

        let generic_unbounded = analyze(
            r#"
            fn f[T](r: &T) T { ret match r { p: p }; }
            "#,
        );
        assert!(
            generic_unbounded.errors.iter().any(|error| error.code == "S10"),
            "bare match binding of &T without Copy bound was accepted: {:?}",
            generic_unbounded.errors
        );

        let generic_copy = analyze(
            r#"
            trait Copy {}
            fn f[T: Copy](r: &T) T { ret match r { p: p }; }
            "#,
        );
        assert!(
            generic_copy.errors.is_empty(),
            "bare match binding of &T with T: Copy was rejected: {:?}",
            generic_copy.errors
        );

        let ref_binding = analyze(
            r#"
            struct S { x: i64 }
            fn main() void {
                const v = S { x: 1 };
                const n = match &v { ref p: p.x };
            }
            "#,
        );
        assert!(
            ref_binding.errors.is_empty(),
            "ref match binding of &S was rejected: {:?}",
            ref_binding.errors
        );

        let exclusive_reborrow = analyze(
            r#"
            fn bump(p: &i64!) i64 { *p += 1; ret *p; }
            fn go(r: &i64!) i64 { ret match &r! { p: bump(p) }; }
            "#,
        );
        assert!(
            exclusive_reborrow.errors.is_empty(),
            "exclusive reborrow through &(&T!)! was rejected: {:?}",
            exclusive_reborrow.errors
        );

        let shared_to_mut = analyze(
            r#"
            fn bump(p: &i64!) i64 { *p += 1; ret *p; }
            fn go(r: &&i64!) i64 { ret match r { p: bump(p) }; }
            "#,
        );
        assert!(
            shared_to_mut.errors.iter().any(|error| error.code == "S10"),
            "loading &T! out of &&T! via bare match binding was accepted: {:?}",
            shared_to_mut.errors
        );
    }

    #[test]
    fn batch6_slice_constructors_and_generic_fn_values_are_checked() {
        let rebind_variadic = analyze(
            r#"
            fn f(xs: [i64], ...items: i64) void {
                var ys = xs;
                var r = &items!;
                r = &ys!;
                r[0] = 9;
            }
            "#,
        );
        assert!(
            rebind_variadic.errors.iter().any(|error| error.code == "S07"),
            "rebinding variadic buffer reference was accepted: {:?}",
            rebind_variadic.errors
        );

        let unknown_generic_enum = analyze(
            r#"
            enum Mb[T] { Som(T), Non }
            fn bad(x: i64) i64 { ret x; }
            fn main() void { const k = bad(Mb.Non); }
            "#,
        );
        assert!(
            unknown_generic_enum.errors.iter().any(|error| error.code == "S14"),
            "untyped generic unit variant was accepted: {:?}",
            unknown_generic_enum.errors
        );

        let generic_fn_val = analyze(
            r#"
            fn sz[T]() usize { ret 1; }
            fn main() void { const k: fn() usize = sz; }
            "#,
        );
        assert!(
            generic_fn_val.errors.iter().any(|error| error.code == "S06"),
            "generic function used as function value was accepted: {:?}",
            generic_fn_val.errors
        );
    }
}

/// The short name of a trait type (`Copy` for `Copy` or `prelude.Copy`).
fn semantic_trait_short_name(ty: &TypeKind) -> Option<&str> {
    match ty {
        TypeKind::Named { name, .. } => Some(name.rsplit('.').next().unwrap_or(name)),
        _ => None,
    }
}
