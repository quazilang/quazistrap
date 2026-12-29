// Quazi Programming Language
// Copyright (c) 2026 quazilang
// SPDX-License-Identifier: 0BSD

//! Bounded source control flow with a lowering-shared subset of operand control.
//! Opaque regions do not order their internal calls/effects. Captures, destruction,
//! implicit runtime effects and typed accesses remain unverified; these graphs
//! grant no ownership permission and are not artifact certificates.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::Arc;

use super::{
    Analyzer, OwnershipArgumentRole, OwnershipArgumentValue, OwnershipCallArguments,
    OwnershipCapability, OwnershipResult, SymbolKind, item_should_include,
    ownership::SourceOwnershipCall,
};
use crate::cancel::Cancelled;
use crate::evaluation::{
    ExpressionControl, PlaceUpdateForm, PrimitiveMethod, expression_control,
    ordered_call_arguments, resolve_primitive_method,
};
use crate::parser::ast::*;

pub type OwnershipFlowBlockId = usize;

/// The values of an expanded format call in the order they run.
fn written_format_values(expanded: &crate::parser::format::ExpandedFormatArgs) -> Vec<&Expr> {
    crate::parser::format::format_evaluation_order(&expanded.args)
        .into_iter()
        .map(|index| &expanded.args[index])
        .collect()
}

/// Template expansions of format calls, keyed by call span; `None` when the
/// call has no literal template (lowering then formats at run time).
type FormatExpansions = HashMap<(usize, usize), Option<crate::parser::format::ExpandedFormatArgs>>;
/// A format call the builder met without an expansion: its span and arguments.
type FormatRequest = ((usize, usize), Vec<Expr>);
/// Rebuilds of one family while nested format calls keep requesting expansions.
const FORMAT_EXPANSION_ROUNDS: usize = 8;
pub type OwnershipFlowScopeId = usize;

#[derive(Debug, Clone)]
pub struct OwnershipControlFlow {
    pub entry: OwnershipFlowBlockId,
    pub blocks: Vec<OwnershipFlowBlock>,
    pub scopes: Vec<OwnershipFlowScope>,
    /// Lexically deferred evaluations, with no synchronous incoming edge.
    pub deferred: Vec<OwnershipDeferredFlow>,
}

#[derive(Debug, Clone)]
pub struct OwnershipDeferredFlow {
    pub span: Span,
    pub graph: Arc<OwnershipControlFlow>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnershipFlowScopeKind {
    Function,
    Block,
    Loop,
    Closure,
}

#[derive(Debug, Clone)]
pub struct OwnershipFlowScope {
    pub span: Span,
    pub parent: Option<OwnershipFlowScopeId>,
    pub kind: OwnershipFlowScopeKind,
}

#[derive(Debug, Clone)]
pub struct OwnershipFlowBlock {
    /// Active lexical scopes, outermost first.
    pub scopes: Vec<OwnershipFlowScopeId>,
    pub events: Vec<OwnershipFlowEvent>,
    pub terminator: OwnershipFlowTerminator,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnershipEvaluationKind {
    Statement,
    Condition,
    Return,
    LoopUpdate,
    IterationInput,
    ClosureBody,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnershipIterationStage {
    Prepare,
    Next,
}

#[derive(Debug, Clone)]
pub enum OwnershipFlowEvent {
    EnterScope(OwnershipFlowScopeId),
    Statement(Span),
    /// The spans form one opaque region; vector order does not promise runtime
    /// evaluation order. In particular, calls/branches inside a region are not CFG nodes.
    Evaluate {
        spans: Vec<Span>,
        kind: OwnershipEvaluationKind,
        /// Every expression of the region is a name, a literal, a field path
        /// rooted at a name or a closure literal (possibly grouped): it calls
        /// nothing and changes no storage.
        effect_free: bool,
    },
    /// Result identity after the scheduled operands. Physical operations,
    /// traps, allocations and ownership effects remain unverified.
    ExpressionResult {
        span: Span,
        value: OwnershipExpressionResult,
    },
    /// The direct source call at this span is reached after all actuals
    /// complete. Its result and storage effects remain opaque.
    Invoke { span: Span },
    /// A call of a format function (`str_variadic`, e.g. `println`) after
    /// the expanded template arguments complete in template order. Their
    /// display conversions (which may run `Display` impls) and the callee's
    /// effects remain opaque.
    FormatInvoke {
        span: Span,
    },
    /// The runtime panic is called after its message arguments complete (a
    /// literal message is expanded as a format template); it never returns.
    PanicInvoke {
        span: Span,
    },
    /// A call of an `@api` or `@syscall` declaration after its positional
    /// arguments complete in source order. Foreign effects are unknown.
    ForeignInvoke {
        span: Span,
    },
    /// A call through a local function value or closure, reached after its
    /// positional arguments complete in source order. The target and its
    /// effects are unknown.
    IndirectInvoke {
        span: Span,
    },
    /// A call of a closure literal bound to an immutable local of this
    /// callable (`const f: fn(i32) i32 = |x| ...`), reached after its
    /// positional arguments complete in source order. The target is closed:
    /// its body is one of this callable's deferred graphs (whose events and
    /// call sites are already this callable's), its parameters and result
    /// are plain scalars, and captures are never references. The body runs
    /// here: a flow-sensitive consumer must not treat this as effect-free.
    ClosureInvoke {
        span: Span,
    },
    /// A method call through a `dyn Trait` receiver in a closed program,
    /// reached after the receiver and positional arguments complete. Its
    /// targets are every implementation of the method; their effects compose
    /// through the call site (`OwnershipCallTarget::Closed`), so the call is
    /// modeled. An open program records an `IndirectInvoke` instead.
    DynamicInvoke {
        span: Span,
    },
    /// The place an assignment or increment target reads or writes: its
    /// binding root and projections when classifiable. Aliasing, moves and
    /// destruction of the previous value remain unverified.
    PlaceAccess {
        target: Span,
        access: OwnershipPlaceAccess,
        place: OwnershipArgumentValue,
    },
    /// A `ret` value hands a place out of the callable: by value, or as a
    /// shared/exclusive borrow (`borrow: Some(exclusive)`). Provenance through
    /// other expressions remains with result-retention facts.
    Escape {
        value: Span,
        borrow: Option<bool>,
        place: OwnershipArgumentValue,
    },
    /// A closure created here captures an outer place: moved into its
    /// environment (`moved`) or copied. Its body uses it in a deferred graph.
    Capture {
        closure: Span,
        moved: bool,
        place: OwnershipArgumentValue,
    },
    /// Unknown protocol/storage effects; never a resolved call or effect proof.
    IterationProtocol {
        span: Span,
        stage: OwnershipIterationStage,
    },
}

#[derive(Debug, Clone)]
pub enum OwnershipExpressionResult {
    Group(Span),
    Cast(Span),
    Unary {
        op: UnaryOpKind,
        operand: Span,
    },
    Binary {
        op: BinOpKind,
        left: Span,
        right: Span,
    },
    Truth(Span),
    Boolean(bool),
    TryPayload(Span),
    /// The named target receives the completed value. Releasing the previous
    /// value, the store, moves and aliasing remain unverified.
    NamedAssignment {
        target: Span,
        value: Span,
    },
    /// The named target's previous value is read; no operand is evaluated.
    NamedTargetRead(Span),
    /// A compound update's place is read after its address operands and
    /// before its value; the load itself is unmodeled.
    PlaceTargetRead(Span),
    /// The read target and completed value are combined and stored. Arithmetic
    /// traps or panics, the store and aliasing remain unverified.
    NamedCompoundAssignment {
        op: CompoundAssignOp,
        target: Span,
        value: Span,
    },
    /// The named target is read, adjusted by one and stored; the result is the
    /// new value when `prefix`, else the previous one. Overflow panics remain
    /// unmodeled.
    NamedIncDec {
        op: IncDecOp,
        target: Span,
        prefix: bool,
    },
    /// The positional payloads completed in source order and the named enum
    /// variant is constructed; allocation and payload moves are unmodeled.
    VariantConstructor {
        variant: String,
    },
    /// An arm of the match was chosen and its expression completed.
    Match {
        arms: usize,
    },
    /// The elements completed in source order and the array value is formed.
    ArrayLiteral {
        len: usize,
    },
    /// Field values completed in the struct's declaration order (as lowering
    /// evaluates them, regardless of source order) and the struct is built.
    StructInit {
        name: String,
    },
    /// A built-in method of a primitive receiver (`len`, `as_str`, `as_ptr`)
    /// after the receiver completed.
    BuiltinMethod {
        receiver: Span,
        method: String,
    },
    /// The object completed and the named field is read; the load is unmodeled.
    Field {
        object: Span,
        field: String,
    },
    /// The object and index completed; bounds checks and the load are unmodeled.
    Index {
        object: Span,
        index: Span,
    },
    /// A dereference, field or single-index place is updated after its address
    /// operands and value complete. Place-versus-value reads, bounds and
    /// overflow panics, the store and aliasing remain unverified.
    PlaceUpdate {
        target: Span,
        value: Option<Span>,
        form: OwnershipPlaceUpdate,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnershipPlaceAccess {
    Read,
    Write,
    /// A by-value argument whose parameter capability is `Move`.
    Move,
    /// An argument for a borrowing parameter capability.
    Borrow {
        exclusive: bool,
    },
}

#[derive(Debug, Clone)]
pub enum OwnershipPlaceUpdate {
    Assign,
    Compound(CompoundAssignOp),
    IncDec { op: IncDecOp, prefix: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnershipReturnKind {
    Explicit,
    TryFailure,
    ClosureResult,
}

#[derive(Debug, Clone)]
pub enum OwnershipBranchCondition {
    Expression(Span),
    /// Tests the wrapper's success discriminant, never its pointer truthiness.
    TrySuccess {
        expression: Span,
        operand: Span,
    },
    IterationProtocol(Span),
    /// The match arm at `arm` accepts the evaluated scrutinee (pattern only;
    /// a guard is a separate `Expression` branch).
    MatchArm {
        scrutinee: Span,
        arm: Span,
    },
}

#[derive(Debug, Clone)]
pub enum OwnershipFlowTerminator {
    /// Scope exits are ordered innermost first, for future destruction work.
    Goto {
        target: OwnershipFlowBlockId,
        exited_scopes: Vec<OwnershipFlowScopeId>,
    },
    Branch {
        condition: OwnershipBranchCondition,
        then_target: OwnershipFlowBlockId,
        else_target: OwnershipFlowBlockId,
    },
    /// Normal completion is possible, not proved. `early_return` overapproximates
    /// a `?` anywhere in this region, excluding nested closure bodies.
    Opaque {
        normal: OwnershipFlowBlockId,
        early_return: Option<OwnershipFlowBlockId>,
    },
    Return {
        span: Span,
        kind: OwnershipReturnKind,
        exited_scopes: Vec<OwnershipFlowScopeId>,
    },
    Stop {
        exited_scopes: Vec<OwnershipFlowScopeId>,
    },
}

impl OwnershipFlowTerminator {
    pub fn successors(&self) -> Vec<OwnershipFlowBlockId> {
        match self {
            Self::Goto { target, .. } => vec![*target],
            Self::Branch {
                then_target,
                else_target,
                ..
            } => vec![*then_target, *else_target],
            Self::Opaque {
                normal,
                early_return,
            } => std::iter::once(*normal)
                .chain(early_return.iter().copied())
                .collect(),
            Self::Return { .. } | Self::Stop { .. } => Vec::new(),
        }
    }
}

enum ValidationError {
    Cancelled,
    Invalid(String),
}

/// A name, a literal, a field path rooted at a name (`p.left.x`) or a
/// closure literal, possibly grouped: evaluating it calls nothing and changes
/// no storage. Reading such a place is recorded separately as its
/// `PlaceAccess`; a closure's captures are `Capture` events and its body is a
/// deferred graph.
fn is_effect_free_operand(expression: &Expr) -> bool {
    match &expression.node {
        ExprKind::Literal(_) | ExprKind::Closure { .. } => true,
        ExprKind::Group(inner) => is_effect_free_operand(inner),
        _ => is_name_path(expression),
    }
}

/// A name or a chain of field projections of one, possibly grouped.
fn is_name_path(expression: &Expr) -> bool {
    match &expression.node {
        ExprKind::Ident(_) => true,
        ExprKind::Group(inner) => is_name_path(inner),
        ExprKind::Field { object, .. } => is_name_path(object),
        _ => false,
    }
}

/// A declared intrinsic whose call only reads its arguments (values, or the
/// bytes of a `str` view) and returns a fresh scalar: it writes no storage,
/// keeps no argument and touches no runtime state. Identified by the declared
/// intrinsic identity, never by the wrapper's name, and only for a
/// non-generic signature of scalars (plus the `str` operand of `strlen` and
/// `str.byte_at`): `quazi.f64.to_bits` emits no code, so a declaration that
/// passes a reference through it would return its argument.
pub(super) fn pure_value_intrinsic(
    attributes: &[Attribute],
    generic_params: &[String],
    params: &[Param],
    return_ty: &Type,
) -> bool {
    let Some(AttrArg::Positional(AttrVal::Str(name))) = attributes
        .iter()
        .find(|attribute| attribute.name == "intrinsic")
        .and_then(|attribute| attribute.args.first())
    else {
        return false;
    };
    let reads_text = match name.as_str() {
        "quazi.str.byte_at" | "quazi.strlen" => true,
        "quazi.int.wrapping_add"
        | "quazi.int.wrapping_sub"
        | "quazi.int.wrapping_mul"
        | "quazi.f64.to_bits"
        | "quazi.f64.from_bits"
        | "quazi.f64.sqrt" => false,
        _ => return false,
    };
    generic_params.is_empty()
        && is_plain_scalar(&return_ty.node)
        && params.iter().enumerate().all(|(index, param)| {
            !param.variadic
                && (is_plain_scalar(&param.ty.node)
                    || (reads_text && index == 0 && matches!(param.ty.node, TypeKind::Str)))
        })
}

/// An integer, floating or boolean value type.
pub(super) fn is_plain_scalar(ty: &TypeKind) -> bool {
    matches!(
        ty,
        TypeKind::Int8
            | TypeKind::Int16
            | TypeKind::Int32
            | TypeKind::Int64
            | TypeKind::Uint8
            | TypeKind::Uint16
            | TypeKind::Uint32
            | TypeKind::Uint64
            | TypeKind::Isize
            | TypeKind::Usize
            | TypeKind::Float32
            | TypeKind::Float64
            | TypeKind::Bool
    )
}

/// The parameter slot a place is rooted at, with the place.
fn slot_of(place: &OwnershipArgumentValue) -> Option<(usize, &super::OwnershipPlace)> {
    match place {
        OwnershipArgumentValue::Place(place) => match place.root.storage {
            super::OwnershipPlaceStorage::Parameter(slot) => Some((slot, place)),
            _ => None,
        },
        _ => None,
    }
}

/// Source effects of one callable on its parameter slots, collected from its
/// graph and deferred closure graphs. A conservative source summary toward
/// the D-014 export contract, not an artifact certificate.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OwnershipParameterEffects {
    /// Parameters (or places rooted at them) read as values.
    pub read: BTreeSet<usize>,
    /// Parameters with a written place; a write through a dereference is
    /// visible to the caller, other writes change the callee's copy.
    pub written: BTreeSet<usize>,
    pub written_through_reference: BTreeSet<usize>,
    /// Parameters passed to a callee's `Move` parameter.
    pub moved: BTreeSet<usize>,
    pub borrowed: BTreeSet<usize>,
    pub borrowed_exclusive: BTreeSet<usize>,
    /// Parameters a `ret` hands out by value or as a borrow.
    pub returned: BTreeSet<usize>,
    pub returned_borrow: BTreeSet<usize>,
    /// Parameters captured by a closure created in the body.
    pub captured: BTreeSet<usize>,
    pub writes_globals: bool,
    /// Opaque regions and indirect, foreign or format calls whose effects
    /// these sets do not include; zero means every source effect is modeled.
    pub unmodeled: usize,
    /// A resolved callee, transitively, has unmodeled effects or no source
    /// summary, so composed effects may be incomplete.
    pub callee_unmodeled: bool,
}

impl OwnershipControlFlow {
    /// Writes through a reference parameter of a closure literal in this
    /// graph or its deferred graphs: closure span -> parameter positions.
    /// `closure_parameters` names each closure's parameters by span.
    pub fn closure_parameter_writes(
        &self,
        closure_parameters: &std::collections::BTreeMap<(usize, usize), &Vec<String>>,
    ) -> std::collections::BTreeMap<(usize, usize), BTreeSet<usize>> {
        let mut writes = std::collections::BTreeMap::<(usize, usize), BTreeSet<usize>>::new();
        let mut pending: Vec<&OwnershipControlFlow> = vec![self];
        while let Some(graph) = pending.pop() {
            pending.extend(graph.deferred.iter().map(|deferred| deferred.graph.as_ref()));
            for event in graph.blocks.iter().flat_map(|block| block.events.iter()) {
                let OwnershipFlowEvent::PlaceAccess {
                    access: OwnershipPlaceAccess::Write,
                    place: OwnershipArgumentValue::Place(place),
                    ..
                } = event
                else {
                    continue;
                };
                if !matches!(place.root.storage, super::OwnershipPlaceStorage::ClosureParameter)
                    || !place.projections.iter().any(|projection| {
                        matches!(projection, super::OwnershipProjection::Deref { .. })
                    })
                {
                    continue;
                }
                let binding = &place.root.binding;
                let key = (binding.span.start, binding.span.end);
                if let Some(index) = closure_parameters
                    .get(&key)
                    .and_then(|params| params.iter().position(|name| *name == binding.name))
                {
                    writes.entry(key).or_default().insert(index);
                }
            }
        }
        writes
    }

    /// Collect parameter effects from this graph and its deferred graphs.
    pub fn parameter_effects(&self) -> OwnershipParameterEffects {
        let mut effects = OwnershipParameterEffects::default();
        let mut pending: Vec<&OwnershipControlFlow> = vec![self];
        while let Some(graph) = pending.pop() {
            pending.extend(
                graph
                    .deferred
                    .iter()
                    .map(|deferred| deferred.graph.as_ref()),
            );
            for event in graph.blocks.iter().flat_map(|block| block.events.iter()) {
                match event {
                    OwnershipFlowEvent::PlaceAccess { access, place, .. } => {
                        if let OwnershipArgumentValue::Place(written) = place
                            && *access == OwnershipPlaceAccess::Write
                            && matches!(written.root.storage, super::OwnershipPlaceStorage::Global)
                        {
                            effects.writes_globals = true;
                        }
                        let Some((slot, place)) = slot_of(place) else {
                            continue;
                        };
                        match access {
                            OwnershipPlaceAccess::Read => {
                                effects.read.insert(slot);
                            }
                            OwnershipPlaceAccess::Write => {
                                effects.written.insert(slot);
                                if place.projections.iter().any(|projection| {
                                    matches!(projection, super::OwnershipProjection::Deref { .. })
                                }) {
                                    effects.written_through_reference.insert(slot);
                                }
                            }
                            OwnershipPlaceAccess::Move => {
                                effects.moved.insert(slot);
                            }
                            OwnershipPlaceAccess::Borrow { exclusive } => {
                                effects.borrowed.insert(slot);
                                if *exclusive {
                                    effects.borrowed_exclusive.insert(slot);
                                }
                            }
                        }
                    }
                    OwnershipFlowEvent::Escape { borrow, place, .. } => {
                        if let Some((slot, _)) = slot_of(place) {
                            if borrow.is_some() {
                                effects.returned_borrow.insert(slot);
                            } else {
                                effects.returned.insert(slot);
                            }
                        }
                    }
                    OwnershipFlowEvent::Capture { place, .. } => {
                        if let Some((slot, _)) = slot_of(place) {
                            effects.captured.insert(slot);
                        }
                    }
                    OwnershipFlowEvent::Evaluate {
                        effect_free: true, ..
                    } => {}
                    OwnershipFlowEvent::Evaluate { .. }
                    | OwnershipFlowEvent::IndirectInvoke { .. }
                    | OwnershipFlowEvent::ForeignInvoke { .. }
                    | OwnershipFlowEvent::FormatInvoke { .. } => effects.unmodeled += 1,
                    _ => {}
                }
            }
        }
        effects
    }

    /// Validate structural edges and lexical-scope transfers only. This does
    /// not validate expression effects, ownership, destruction or feasibility.
    pub fn validate(&self) -> Result<(), String> {
        self.validate_with_checkpoint(&mut || Ok(()))
            .map_err(|error| match error {
                ValidationError::Invalid(message) => message,
                ValidationError::Cancelled => unreachable!("noncancellable validation"),
            })
    }

    fn validate_with_checkpoint<F>(&self, checkpoint: &mut F) -> Result<(), ValidationError>
    where
        F: FnMut() -> Result<(), Cancelled>,
    {
        let mut pending = vec![self];
        let mut seen = std::collections::HashSet::new();
        let invalid = |message: &str| ValidationError::Invalid(message.to_string());
        while let Some(graph) = pending.pop() {
            checkpoint().map_err(|_| ValidationError::Cancelled)?;
            if !seen.insert(graph as *const Self) {
                continue;
            }
            if graph.entry >= graph.blocks.len() {
                return Err(invalid("entry block is out of range"));
            }
            let entry = &graph.blocks[graph.entry];
            if entry.scopes.len() != 1 || !entry.events.iter().any(|event| matches!(event, OwnershipFlowEvent::EnterScope(scope) if Some(scope) == entry.scopes.first())) {
                return Err(invalid("entry does not introduce its callable scope"));
            }
            let Some(root_scope) = graph.scopes.get(entry.scopes[0]) else {
                return Err(invalid("entry scope is out of range"));
            };
            if root_scope.parent.is_some()
                || !matches!(
                    root_scope.kind,
                    OwnershipFlowScopeKind::Function | OwnershipFlowScopeKind::Closure
                )
            {
                return Err(invalid("entry scope is not a callable scope"));
            }
            for (index, scope) in graph.scopes.iter().enumerate() {
                checkpoint().map_err(|_| ValidationError::Cancelled)?;
                if scope.parent.is_some_and(|parent| parent >= index) {
                    return Err(invalid("scope parent is not an earlier scope"));
                }
            }
            for block in &graph.blocks {
                checkpoint().map_err(|_| ValidationError::Cancelled)?;
                let mut parent = None;
                for scope in &block.scopes {
                    let Some(info) = graph.scopes.get(*scope) else {
                        return Err(invalid("block scope is out of range"));
                    };
                    if info.parent != parent {
                        return Err(invalid("block scopes do not form a lexical chain"));
                    }
                    parent = Some(*scope);
                }
                for event in &block.events {
                    if let OwnershipFlowEvent::EnterScope(scope) = event
                        && block.scopes.last() != Some(scope)
                    {
                        return Err(invalid("scope entry does not match block scopes"));
                    }
                }
                let full_exit = block.scopes.iter().rev().copied().collect::<Vec<_>>();
                match &block.terminator {
                    OwnershipFlowTerminator::Return { exited_scopes, .. }
                    | OwnershipFlowTerminator::Stop { exited_scopes }
                        if *exited_scopes != full_exit =>
                    {
                        return Err(invalid(
                            "terminal transfer does not exit every active scope",
                        ));
                    }
                    _ => {}
                }
                for target in block.terminator.successors() {
                    checkpoint().map_err(|_| ValidationError::Cancelled)?;
                    let Some(destination) = graph.blocks.get(target) else {
                        return Err(invalid("edge target is out of range"));
                    };
                    let common = block
                        .scopes
                        .iter()
                        .zip(&destination.scopes)
                        .take_while(|(left, right)| left == right)
                        .count();
                    if common < block.scopes.len().min(destination.scopes.len()) {
                        return Err(invalid("edge jumps between unrelated lexical scopes"));
                    }
                    let exits = block.scopes[common..]
                        .iter()
                        .rev()
                        .copied()
                        .collect::<Vec<_>>();
                    match &block.terminator {
                        OwnershipFlowTerminator::Goto { exited_scopes, .. }
                            if *exited_scopes == exits => {}
                        OwnershipFlowTerminator::Goto { .. } => {
                            return Err(invalid("edge has incorrect exited scopes"));
                        }
                        _ if exits.is_empty() => {}
                        _ => return Err(invalid("non-goto edge silently exits a scope")),
                    }
                    if destination.scopes.len() > common
                        && (destination.scopes.len() != common + 1
                            || !destination.events.iter().any(|event| matches!(event, OwnershipFlowEvent::EnterScope(scope) if Some(scope) == destination.scopes.last())))
                    {
                        return Err(invalid("edge enters a scope without scope-entry evidence"));
                    }
                }
            }
            for deferred in &graph.deferred {
                checkpoint().map_err(|_| ValidationError::Cancelled)?;
                pending.push(deferred.graph.as_ref());
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub(super) struct FlowLimits {
    pub nodes: usize,
    pub blocks: usize,
    pub edges: usize,
    pub depth: usize,
}
impl Default for FlowLimits {
    fn default() -> Self {
        Self {
            nodes: 1_000_000,
            blocks: 250_000,
            edges: 500_000,
            depth: 64,
        }
    }
}
/// The limits apply to each function's graph; the whole program may use
/// `PROGRAM_FLOW_FACTOR` times as much, so a large program is not rejected
/// for its size while a pathological one still is.
const PROGRAM_FLOW_FACTOR: usize = 64;

struct Budget {
    limits: FlowLimits,
    /// The current function's graph.
    nodes: usize,
    blocks: usize,
    edges: usize,
    /// Every finished function's graph.
    spent: (usize, usize, usize),
}
enum FlowError {
    Cancelled,
    Limit(Span),
    Invalid(Span, String),
}
type FlowResult<T> = Result<T, FlowError>;

impl Budget {
    fn node(&mut self, span: Span) -> FlowResult<()> {
        self.charge(1, span)
    }
    fn charge(&mut self, count: usize, span: Span) -> FlowResult<()> {
        self.nodes = self.nodes.saturating_add(count);
        if self.nodes > self.limits.nodes {
            Err(FlowError::Limit(span))
        } else {
            Ok(())
        }
    }
    /// Start a function's graph: the previous one counts toward the whole
    /// program's budget. False when the program exceeds it.
    fn start_function(&mut self) -> bool {
        self.spent.0 = self.spent.0.saturating_add(self.nodes);
        self.spent.1 = self.spent.1.saturating_add(self.blocks);
        self.spent.2 = self.spent.2.saturating_add(self.edges);
        (self.nodes, self.blocks, self.edges) = (0, 0, 0);
        self.spent.0 <= self.limits.nodes.saturating_mul(PROGRAM_FLOW_FACTOR)
            && self.spent.1 <= self.limits.blocks.saturating_mul(PROGRAM_FLOW_FACTOR)
            && self.spent.2 <= self.limits.edges.saturating_mul(PROGRAM_FLOW_FACTOR)
    }
    fn depth(&self, depth: usize, span: Span) -> FlowResult<()> {
        if depth > self.limits.depth {
            Err(FlowError::Limit(span))
        } else {
            Ok(())
        }
    }
}

impl Analyzer {
    pub(super) fn record_ownership_control_flow<F>(
        &mut self,
        program: &Program,
        checkpoint: &mut F,
    ) -> Result<BTreeMap<String, Arc<OwnershipControlFlow>>, Cancelled>
    where
        F: FnMut() -> Result<(), Cancelled>,
    {
        self.record_ownership_control_flow_with_limits(program, checkpoint, FlowLimits::default())
    }

    pub(super) fn record_ownership_control_flow_with_limits<F>(
        &mut self,
        program: &Program,
        checkpoint: &mut F,
        limits: FlowLimits,
    ) -> Result<BTreeMap<String, Arc<OwnershipControlFlow>>, Cancelled>
    where
        F: FnMut() -> Result<(), Cancelled>,
    {
        let mut budget = Budget {
            limits,
            nodes: 0,
            blocks: 0,
            edges: 0,
            spent: (0, 0, 0),
        };
        let mut result = BTreeMap::new();
        let mut expansions = FormatExpansions::new();
        for item in &program.items {
            checkpoint()?;
            let functions = match &item.node {
                ItemKind::Fn { .. } => vec![(None, item)],
                ItemKind::Impl {
                    for_ty, methods, ..
                } => {
                    if budget.charge(methods.len(), item.span).is_err() {
                        self.push_error(
                            item.span,
                            "S14",
                            "ownership control flow exceeds its per-function compiler node limit"
                                .into(),
                        );
                        return Ok(BTreeMap::new());
                    }
                    let mut functions = Vec::new();
                    for method in methods {
                        checkpoint()?;
                        functions.push((Some(&for_ty.node), method));
                    }
                    functions
                }
                _ => Vec::new(),
            };
            for (target, function) in functions {
                checkpoint()?;
                let ItemKind::Fn {
                    name,
                    attributes,
                    body: Some(body),
                    ..
                } = &function.node
                else {
                    continue;
                };
                if !item_should_include(attributes)
                    || attributes.iter().any(|attribute| {
                        matches!(attribute.name.as_str(), "intrinsic" | "syscall" | "api")
                    })
                {
                    continue;
                }
                let canonical = target
                    .map(|target| format!("{}.{name}", super::declare::type_kind_base_name(target)))
                    .unwrap_or_else(|| self.retention_source_name(name, attributes, function.span));
                if !budget.start_function() {
                    self.push_error(
                        function.span,
                        "S14",
                        format!(
                            "ownership control flow of the program exceeds its compiler limit ({PROGRAM_FLOW_FACTOR} times {} nodes / {} blocks / {} edges)",
                            limits.nodes, limits.blocks, limits.edges
                        ),
                    );
                    return Ok(BTreeMap::new());
                }
                if budget.charge(canonical.len(), function.span).is_err() {
                    self.push_error(
                        function.span,
                        "S14",
                        "ownership control flow exceeds its per-function compiler node limit".into(),
                    );
                    return Ok(BTreeMap::new());
                }
                // Format calls are expanded outside the builder, which only
                // borrows source and expansion trees; nested calls inside an
                // expansion are requested by the following round.
                let counters = (budget.nodes, budget.blocks, budget.edges);
                let mut rounds = 0;
                let built = loop {
                    let built =
                        build_family(self, &canonical, body, &expansions, &mut budget, checkpoint);
                    let requests = match &built {
                        Ok((_, requests)) if rounds < FORMAT_EXPANSION_ROUNDS => requests
                            .iter()
                            .filter(|(span, _)| !expansions.contains_key(span))
                            .cloned()
                            .collect::<Vec<_>>(),
                        _ => Vec::new(),
                    };
                    if requests.is_empty() {
                        break built.map(|(graph, _)| graph);
                    }
                    for (span, args) in requests {
                        checkpoint()?;
                        let expansion = crate::parser::format::expand_format_call_args(&args);
                        expansions.insert(span, expansion);
                    }
                    (budget.nodes, budget.blocks, budget.edges) = counters;
                    rounds += 1;
                };
                match built {
                    Ok(graph) => {
                        result.insert(canonical, graph);
                    }
                    Err(FlowError::Cancelled) => return Err(Cancelled),
                    Err(FlowError::Invalid(span, message)) => {
                        self.push_error(
                            span,
                            "S14",
                            format!("invalid ownership source control flow: {message}"),
                        );
                        return Ok(BTreeMap::new());
                    }
                    Err(FlowError::Limit(span)) => {
                        self.push_error(span, "S14", format!("ownership control flow of this function exceeds its compiler limit ({} nodes / {} blocks / {} edges / {} levels)", limits.nodes, limits.blocks, limits.edges, limits.depth));
                        return Ok(BTreeMap::new());
                    }
                }
            }
        }
        checkpoint()?;
        Ok(result)
    }
}

#[derive(Clone)]
struct LoopContext {
    break_target: usize,
    continue_target: usize,
    break_depth: usize,
    continue_depth: usize,
}
struct Sequence<'a> {
    statements: &'a [Stmt],
    index: usize,
    current: usize,
    scopes: Vec<usize>,
    loops: Vec<LoopContext>,
    next: usize,
    exited: Vec<usize>,
}
struct Builder<'a, 'b, F> {
    graph: OwnershipControlFlow,
    closures: Vec<&'a Expr>,
    expansions: &'a FormatExpansions,
    format_requests: Vec<FormatRequest>,
    target_places: Option<&'b BTreeMap<(usize, usize), OwnershipArgumentValue>>,
    read_places: Option<&'b BTreeMap<(usize, usize), OwnershipArgumentValue>>,
    return_places: Option<&'b super::places::ReturnFacts>,
    capture_places: Option<&'b super::places::CaptureFacts>,
    finished: Vec<bool>,
    analyzer: &'b Analyzer,
    sites: Option<&'b BTreeMap<(usize, usize), SourceOwnershipCall>>,
    /// Declaration spans of immutable locals bound to plain-scalar closure
    /// literals, shared by the builders of one callable's graph family.
    closed_closures: &'b mut BTreeSet<(usize, usize)>,
    budget: &'b mut Budget,
    checkpoint: &'b mut F,
}

enum Root<'a> {
    Function(&'a Block),
    Closure(&'a Expr),
}

struct RootTask<'a> {
    root: Root<'a>,
    depth: usize,
    parent: Option<(usize, Span)>,
}

fn build_family<'a, F>(
    analyzer: &Analyzer,
    caller: &str,
    body: &'a Block,
    expansions: &'a FormatExpansions,
    budget: &mut Budget,
    checkpoint: &mut F,
) -> FlowResult<(Arc<OwnershipControlFlow>, Vec<FormatRequest>)>
where
    F: FnMut() -> Result<(), Cancelled>,
{
    let mut pending = VecDeque::from([RootTask {
        root: Root::Function(body),
        depth: 0,
        parent: None,
    }]);
    let mut drafts = Vec::<(OwnershipControlFlow, Vec<(Span, usize)>)>::new();
    let mut format_requests = Vec::new();
    // Roots run in breadth-first order, so a closure body is built after the
    // statements that bind the closures it can see.
    let mut closed_closures = BTreeSet::new();
    while let Some(RootTask {
        root,
        depth,
        parent,
    }) = pending.pop_front()
    {
        checkpoint().map_err(|_| FlowError::Cancelled)?;
        budget.depth(depth, body.span)?;
        let index = drafts.len();
        if let Some((parent, span)) = parent {
            drafts[parent].1.push((span, index));
        }
        let mut builder = Builder {
            graph: OwnershipControlFlow {
                entry: 0,
                blocks: Vec::new(),
                scopes: Vec::new(),
                deferred: Vec::new(),
            },
            closures: Vec::new(),
            expansions,
            format_requests: Vec::new(),
            target_places: analyzer.ownership_target_places.get(caller),
            read_places: analyzer.ownership_read_places.get(caller),
            return_places: analyzer.ownership_return_places.get(caller),
            capture_places: analyzer.ownership_capture_places.get(caller),
            finished: Vec::new(),
            analyzer,
            sites: analyzer.ownership_call_sites.get(caller),
            closed_closures: &mut closed_closures,
            budget,
            checkpoint,
        };
        builder.root(root)?;
        if builder.finished.iter().any(|finished| !finished) {
            return Err(FlowError::Invalid(
                body.span,
                "unterminated source-flow block".into(),
            ));
        }
        builder
            .graph
            .validate_with_checkpoint(builder.checkpoint)
            .map_err(|error| match error {
                ValidationError::Cancelled => FlowError::Cancelled,
                ValidationError::Invalid(message) => FlowError::Invalid(body.span, message),
            })?;
        for closure in &builder.closures {
            builder.budget.charge(2, closure.span)?;
            pending.push_back(RootTask {
                root: Root::Closure(closure),
                depth: depth + 1,
                parent: Some((index, closure.span)),
            });
        }
        format_requests.append(&mut builder.format_requests);
        drafts.push((builder.graph, Vec::new()));
    }
    let mut completed = vec![None; drafts.len()];
    for (index, (mut graph, children)) in drafts.into_iter().enumerate().rev() {
        checkpoint().map_err(|_| FlowError::Cancelled)?;
        for (span, child) in children {
            checkpoint().map_err(|_| FlowError::Cancelled)?;
            graph.deferred.push(OwnershipDeferredFlow {
                span,
                graph: completed[child].take().expect("built deferred graph"),
            });
        }
        completed[index] = Some(Arc::new(graph));
    }
    Ok((
        completed[0].take().expect("function graph"),
        format_requests,
    ))
}

impl<'a, 'b, F> Builder<'a, 'b, F>
where
    F: FnMut() -> Result<(), Cancelled>,
{
    fn tick(&mut self, span: Span) -> FlowResult<()> {
        (self.checkpoint)().map_err(|_| FlowError::Cancelled)?;
        self.budget.node(span)
    }
    fn block(&mut self, scopes: &[usize], span: Span) -> FlowResult<usize> {
        self.tick(span)?;
        self.budget.depth(scopes.len(), span)?;
        self.budget.blocks += 1;
        if self.budget.blocks > self.budget.limits.blocks {
            return Err(FlowError::Limit(span));
        }
        let id = self.graph.blocks.len();
        self.budget.charge(scopes.len(), span)?;
        self.finished.push(false);
        self.graph.blocks.push(OwnershipFlowBlock {
            scopes: scopes.to_vec(),
            events: Vec::new(),
            terminator: OwnershipFlowTerminator::Stop {
                exited_scopes: Vec::new(),
            },
        });
        Ok(id)
    }
    fn terminate(
        &mut self,
        block: usize,
        terminator: OwnershipFlowTerminator,
        span: Span,
    ) -> FlowResult<()> {
        self.tick(span)?;
        if self.finished[block] {
            return Err(FlowError::Invalid(
                span,
                "source-flow block terminated twice".into(),
            ));
        }
        self.finished[block] = true;
        let exits = match &terminator {
            OwnershipFlowTerminator::Goto { exited_scopes, .. }
            | OwnershipFlowTerminator::Return { exited_scopes, .. }
            | OwnershipFlowTerminator::Stop { exited_scopes } => exited_scopes.len(),
            _ => 0,
        };
        self.budget.charge(exits, span)?;
        self.budget.edges += terminator.successors().len();
        if self.budget.edges > self.budget.limits.edges {
            return Err(FlowError::Limit(span));
        }
        self.graph.blocks[block].terminator = terminator;
        Ok(())
    }
    fn scope(
        &mut self,
        parent: &[usize],
        span: Span,
        kind: OwnershipFlowScopeKind,
    ) -> FlowResult<(Vec<usize>, usize)> {
        self.tick(span)?;
        self.budget.depth(parent.len() + 1, span)?;
        let id = self.graph.scopes.len();
        self.graph.scopes.push(OwnershipFlowScope {
            span,
            parent: parent.last().copied(),
            kind,
        });
        self.budget.charge(parent.len() + 2, span)?;
        let mut scopes = parent.to_vec();
        scopes.push(id);
        let entry = self.block(&scopes, span)?;
        self.graph.blocks[entry]
            .events
            .push(OwnershipFlowEvent::EnterScope(id));
        Ok((scopes, entry))
    }
    fn root(&mut self, root: Root<'a>) -> FlowResult<()> {
        let (span, kind) = match root {
            Root::Function(body) => (body.span, OwnershipFlowScopeKind::Function),
            Root::Closure(expr) => (expr.span, OwnershipFlowScopeKind::Closure),
        };
        let (scopes, entry) = self.scope(&[], span, kind)?;
        self.graph.entry = entry;
        match root {
            Root::Function(body) => {
                let stop = self.block(&[], span)?;
                self.terminate(
                    stop,
                    OwnershipFlowTerminator::Stop {
                        exited_scopes: Vec::new(),
                    },
                    span,
                )?;
                self.sequence(Sequence {
                    statements: &body.stmts,
                    index: 0,
                    current: entry,
                    scopes: scopes.clone(),
                    loops: Vec::new(),
                    next: stop,
                    exited: scopes.into_iter().rev().collect(),
                })
            }
            Root::Closure(closure) => {
                let ExprKind::Closure { body, .. } = &closure.node else {
                    unreachable!();
                };
                let result = self.block(&scopes, body.span)?;
                self.terminate(
                    result,
                    OwnershipFlowTerminator::Return {
                        span: body.span,
                        kind: OwnershipReturnKind::ClosureResult,
                        exited_scopes: scopes.iter().rev().copied().collect(),
                    },
                    body.span,
                )?;
                self.evaluate(
                    entry,
                    &[body],
                    OwnershipEvaluationKind::ClosureBody,
                    result,
                    &scopes,
                )
            }
        }
    }
    /// Evaluate `expressions` in order starting at `current`, then continue at
    /// `complete`. An empty sequence transfers directly to `complete`.
    fn schedule_sequence(
        &mut self,
        pending: &mut Vec<(usize, &'a Expr, usize)>,
        current: usize,
        expressions: Vec<&'a Expr>,
        complete: usize,
        scopes: &[usize],
        span: Span,
    ) -> FlowResult<()> {
        if expressions.is_empty() {
            return self.terminate(
                current,
                OwnershipFlowTerminator::Goto {
                    target: complete,
                    exited_scopes: Vec::new(),
                },
                span,
            );
        }
        let mut next = complete;
        let mut reversed = expressions.into_iter().rev().peekable();
        while let Some(expression) = reversed.next() {
            let entry = if reversed.peek().is_some() {
                self.block(scopes, expression.span)?
            } else {
                current
            };
            pending.push((entry, expression, next));
            next = entry;
        }
        Ok(())
    }

    /// Record the typed place `target` is read or written as, in `block`.
    fn place_access(
        &mut self,
        block: usize,
        target: &Expr,
        access: OwnershipPlaceAccess,
    ) -> FlowResult<()> {
        self.budget.charge(2, target.span)?;
        let place = self
            .target_places
            .and_then(|places| places.get(&(target.span.start, target.span.end)))
            .cloned()
            .unwrap_or(OwnershipArgumentValue::Unknown);
        self.graph.blocks[block]
            .events
            .push(OwnershipFlowEvent::PlaceAccess {
                target: target.span,
                access,
                place,
            });
        Ok(())
    }

    /// Record, at a resolved call's invocation, the places its arguments move
    /// or borrow according to the callee's parameter capabilities. Generic
    /// templates are skipped: their capabilities depend on the specialization.
    fn argument_accesses(&mut self, block: usize, expression: &Expr) -> FlowResult<()> {
        let Some(site) = self
            .sites
            .and_then(|sites| sites.get(&(expression.span.start, expression.span.end)))
        else {
            return Ok(());
        };
        let (Some((name, _)), Some(arguments)) = (site.target.as_ref(), site.arguments.as_ref())
        else {
            return Ok(());
        };
        let Some(signature) = self.analyzer.ownership_signature_index.get(name) else {
            return Ok(());
        };
        if signature.generic_template {
            return Ok(());
        }
        for actual in &arguments.actuals {
            let capability = match actual.role {
                OwnershipArgumentRole::Receiver => signature.receiver.clone(),
                _ => actual
                    .parameter_slot
                    .and_then(|slot| signature.parameters.get(slot).cloned()),
            };
            let access = match capability {
                Some(OwnershipCapability::Move) => OwnershipPlaceAccess::Move,
                Some(OwnershipCapability::SharedBorrow) => {
                    OwnershipPlaceAccess::Borrow { exclusive: false }
                }
                Some(OwnershipCapability::ExclusiveBorrow) => {
                    OwnershipPlaceAccess::Borrow { exclusive: true }
                }
                Some(OwnershipCapability::Copy) | None => continue,
            };
            if !matches!(actual.value, OwnershipArgumentValue::Place(_)) {
                continue;
            }
            self.budget.charge(2, actual.span)?;
            self.graph.blocks[block]
                .events
                .push(OwnershipFlowEvent::PlaceAccess {
                    target: actual.span,
                    access,
                    place: actual.value.clone(),
                });
        }
        Ok(())
    }

    /// Record a value read of `expression` in `block` when it is a recorded
    /// maximal place.
    fn place_read(&mut self, block: usize, expression: &Expr) -> FlowResult<()> {
        let Some(place) = self
            .read_places
            .and_then(|places| places.get(&(expression.span.start, expression.span.end)))
            .cloned()
        else {
            return Ok(());
        };
        self.budget.charge(2, expression.span)?;
        self.graph.blocks[block]
            .events
            .push(OwnershipFlowEvent::PlaceAccess {
                target: expression.span,
                access: OwnershipPlaceAccess::Read,
                place,
            });
        Ok(())
    }

    fn expression_child(
        &mut self,
        pending: &mut Vec<&'a Expr>,
        expression: &'a Expr,
    ) -> FlowResult<()> {
        self.tick(expression.span)?;
        pending.push(expression);
        Ok(())
    }

    fn direct_call_site(
        &self,
        expression: &Expr,
        callee: &Expr,
    ) -> Option<&'b OwnershipCallArguments> {
        if !matches!(callee.node, ExprKind::Ident(_)) {
            return None;
        }
        self.scheduled_call_site(expression, false)
    }

    /// A direct call of the prelude-selected runtime panic.
    fn runtime_panic_call(
        &self,
        expression: &Expr,
        callee: &Expr,
        named_args: &[(String, Expr)],
    ) -> bool {
        named_args.is_empty()
            && matches!(callee.node, ExprKind::Ident(_))
            && self
                .analyzer
                .retention_annotation(expression)
                .and_then(|annotation| annotation.declared_fn())
                .and_then(|name| self.analyzer.resolve_symbol(name))
                .is_some_and(|symbol| self.analyzer.is_runtime_panic(&symbol))
    }

    /// A call resolved to an `@api` or `@syscall` declaration with positional
    /// arguments only. Lowering evaluates them in order (a module namespace
    /// object is not evaluated) and calls the foreign symbol or wrapper.
    fn foreign_call(&self, expression: &Expr, named_args: &[(String, Expr)]) -> bool {
        named_args.is_empty()
            && self
                .analyzer
                .retention_annotation(expression)
                .and_then(|annotation| annotation.declared_fn())
                .and_then(|name| self.analyzer.resolve_symbol(name))
                .is_some_and(|symbol| {
                    let attribute = |wanted: &str| symbol.attributes.iter().any(|a| a == wanted);
                    (attribute("api") || attribute("syscall")) && !attribute("intrinsic")
                })
    }

    /// A direct call of a non-generic format function with positional
    /// arguments, lowered by expanding its literal template.
    fn format_call(&self, expression: &Expr, callee: &Expr, named_args: &[(String, Expr)]) -> bool {
        if !named_args.is_empty() || !matches!(callee.node, ExprKind::Ident(_)) {
            return false;
        }
        let Some(name) = self
            .sites
            .and_then(|sites| sites.get(&(expression.span.start, expression.span.end)))
            .and_then(|site| site.target.as_ref())
            .map(|(name, _)| name)
        else {
            return false;
        };
        name != "fmt.format"
            && self.analyzer.resolve_symbol(name).is_some_and(|symbol| {
                symbol.generic_params.is_empty()
                    && !self.analyzer.is_runtime_panic(&symbol)
                    && symbol
                        .attributes
                        .iter()
                        .any(|attribute| attribute == "str_variadic")
            })
    }

    /// The position of the template among the arguments of a format call.
    fn format_template_slot(&self, call: &Expr) -> usize {
        self.sites
            .and_then(|sites| sites.get(&(call.span.start, call.span.end)))
            .and_then(|site| site.target.as_ref())
            .and_then(|(name, _)| self.analyzer.resolve_symbol(name))
            .filter(|symbol| {
                symbol.attributes.iter().any(|attribute| attribute == crate::parser::format::FORMAT_TEMPLATE)
            })
            .map_or(0, |symbol| symbol.params.len() - 2)
    }

    /// `value(args...)` where `value` is a local or parameter holding a
    /// function value: lowering reads it, then evaluates the positional
    /// arguments in source order, then calls indirectly.
    fn local_value_call(&self, callee: &Expr, named_args: &[(String, Expr)]) -> bool {
        named_args.is_empty()
            && matches!(callee.node, ExprKind::Ident(_))
            && self
                .analyzer
                .retention_annotation(callee)
                .and_then(|annotation| annotation.resolved_binding.as_ref())
                .is_some_and(|binding| {
                    matches!(
                        binding.kind,
                        SymbolKind::Variable { .. } | SymbolKind::Parameter
                    )
                })
    }

    /// Record `const name = |..| ...` when the closure's declared type takes
    /// and returns only plain scalars. Captures need no check: they are
    /// plain copies or owners moved into the environment, never references,
    /// and the body's effects on them are recorded in its deferred graph.
    fn note_closed_closure(&mut self, declaration: Span, value: &Expr) {
        let mut literal = value;
        while let ExprKind::Group(inner) = &literal.node {
            literal = inner;
        }
        if !matches!(literal.node, ExprKind::Closure { once: false, .. }) {
            return;
        }
        let scalar_signature = self
            .analyzer
            .retention_annotation(value)
            .and_then(|annotation| annotation.ty.as_ref())
            .map(|ty| self.analyzer.resolve_type_aliases(ty))
            .is_some_and(|ty| match ty {
                TypeKind::Fn { params, return_ty } => {
                    params.iter().all(|param| is_plain_scalar(&param.node))
                        && (is_plain_scalar(&return_ty.node)
                            || matches!(return_ty.node, TypeKind::Void))
                }
                _ => false,
            });
        if scalar_signature {
            self.closed_closures
                .insert((declaration.start, declaration.end));
        }
    }

    /// The callee is an immutable local bound to a recorded closure literal.
    fn closed_closure_call(&self, callee: &Expr) -> bool {
        self.analyzer
            .retention_annotation(callee)
            .and_then(|annotation| annotation.resolved_binding.as_ref())
            .is_some_and(|binding| {
                matches!(binding.kind, SymbolKind::Variable { mutable: false })
                    && self
                        .closed_closures
                        .contains(&(binding.span.start, binding.span.end))
            })
    }

    /// Evaluate `operands` in order, then an `IndirectInvoke` whose target
    /// and effects are unknown (or a `ClosureInvoke` of a closed local
    /// closure), then continue at `normal`.
    fn indirect_call(
        &mut self,
        pending: &mut Vec<(usize, &'a Expr, usize)>,
        current: usize,
        operands: Vec<&'a Expr>,
        expression: &'a Expr,
        normal: usize,
        scopes: &[usize],
    ) -> FlowResult<()> {
        let span = expression.span;
        let closed = matches!(
            &expression.node,
            ExprKind::Call { callee, .. } if self.closed_closure_call(callee)
        );
        let site = self.sites.and_then(|sites| sites.get(&(span.start, span.end)));
        let dynamic_closed = site.is_some_and(|site| {
            site.dynamic.as_ref().is_some_and(|(trait_name, method)| {
                matches!(&expression.node, ExprKind::MethodCall { .. })
                    && self.analyzer.closed_dynamic_targets(trait_name, method).is_some()
            }) || site.function_value.as_ref().is_some_and(|ty| {
                !closed
                    && matches!(&expression.node, ExprKind::Call { .. })
                    && self.analyzer.closed_function_value_targets(ty).is_some()
            })
        });
        let invocation = self.block(scopes, span)?;
        self.graph.blocks[invocation].events.push(if closed {
            OwnershipFlowEvent::ClosureInvoke { span }
        } else if dynamic_closed {
            OwnershipFlowEvent::DynamicInvoke { span }
        } else {
            OwnershipFlowEvent::IndirectInvoke { span }
        });
        self.terminate(
            invocation,
            OwnershipFlowTerminator::Opaque {
                normal,
                early_return: None,
            },
            span,
        )?;
        self.budget.charge(1 + operands.len() * 3, span)?;
        self.schedule_sequence(pending, current, operands, invocation, scopes, span)
    }

    /// `receiver.method(args...)` on a `dyn Trait` receiver: lowering
    /// evaluates the receiver, then the positional arguments in source order,
    /// then calls through the vtable.
    fn dynamic_method_call(
        &self,
        object: &Expr,
        method: &str,
        named_args: &[(String, Expr)],
    ) -> bool {
        method != "free"
            && named_args.is_empty()
            && self
                .analyzer
                .retention_annotation(object)
                .and_then(|annotation| annotation.ty.as_ref())
                .is_some_and(|ty| match self.analyzer.resolve_type_aliases(ty) {
                    TypeKind::Dyn { .. } => true,
                    // `&dyn Trait` / `&dyn Trait!` dispatch the same way.
                    TypeKind::Ref { inner } | TypeKind::MutRef { inner } => matches!(
                        self.analyzer.resolve_type_aliases(&inner.node),
                        TypeKind::Dyn { .. }
                    ),
                    _ => false,
                })
    }

    /// `Variant(payloads...)`: analysis types the call as an enum with that
    /// variant, and the callee is not a function or a local value. Lowering
    /// evaluates the positional payloads in source order.
    fn variant_constructor<'e>(
        &self,
        expression: &Expr,
        callee: &'e Expr,
        named_args: &[(String, Expr)],
    ) -> Option<&'e str> {
        let ExprKind::Ident(variant) = &callee.node else {
            return None;
        };
        let local = self
            .analyzer
            .retention_annotation(callee)
            .and_then(|annotation| annotation.resolved_binding.as_ref())
            .is_some_and(|binding| {
                matches!(
                    binding.kind,
                    SymbolKind::Variable { .. } | SymbolKind::Parameter
                )
            });
        (named_args.is_empty()
            && !local
            && self.analyzer.bc_is_enum_constructor(expression, variant))
        .then_some(variant.as_str())
    }

    /// `Enum.Variant(payloads...)`: the object names an enum type (not a
    /// local), the variant exists and no associated function of that name
    /// takes the call. Lowering's enum-namespace path evaluates the
    /// positional payloads in source order.
    fn qualified_variant_constructor<'e>(
        &self,
        object: &Expr,
        method: &'e str,
        type_args: &[Type],
        named_args: &[(String, Expr)],
    ) -> Option<&'e str> {
        let ExprKind::Ident(type_name) = &object.node else {
            return None;
        };
        let local = self
            .analyzer
            .retention_annotation(object)
            .and_then(|annotation| annotation.resolved_binding.as_ref())
            .is_some_and(|binding| {
                matches!(
                    binding.kind,
                    SymbolKind::Variable { .. } | SymbolKind::Parameter
                )
            });
        let is_type = self
            .analyzer
            .resolve_symbol(type_name)
            .is_some_and(|symbol| symbol.kind == SymbolKind::TypeName);
        (named_args.is_empty()
            && type_args.is_empty()
            && !local
            && is_type
            && self
                .analyzer
                .enums
                .get(type_name.as_str())
                .is_some_and(|info| info.variants.contains_key(method))
            && self
                .analyzer
                .resolve_symbol(&format!("{type_name}.{method}"))
                .is_none())
        .then_some(method)
    }

    /// A struct initializer's values in written order, as lowering runs them
    /// (D-049), with the canonical struct name; `None` when the declaration
    /// is unknown.
    fn struct_init_order<'e>(
        &self,
        expression: &Expr,
        fields: &'e [(String, Expr)],
    ) -> Option<(String, Vec<&'e Expr>)> {
        let annotation = self.analyzer.retention_annotation(expression)?;
        let Some(TypeKind::Named { name, .. }) = annotation
            .ty
            .as_ref()
            .map(|ty| self.analyzer.resolve_type_aliases(ty))
        else {
            return None;
        };
        let declared = self.analyzer.struct_defs.get(&name)?;
        fields
            .iter()
            .all(|(written, _)| declared.iter().any(|(field, _)| field == written))
            .then(|| (name, fields.iter().map(|(_, value)| value).collect()))
    }

    /// A method call lowered through ordinary resolved inherent dispatch: the
    /// receiver value first, then the declaration-slot actuals. Namespace
    /// calls have no receiver actual; `free` has a separate destruction path.
    fn method_call_site(
        &self,
        expression: &Expr,
        method: &str,
    ) -> Option<&'b OwnershipCallArguments> {
        if method == "free" {
            return None;
        }
        let arguments = self.scheduled_call_site(expression, true)?;
        arguments
            .actuals
            .iter()
            .any(|actual| actual.role == OwnershipArgumentRole::Receiver)
            .then_some(arguments)
    }

    /// A built-in method without arguments on a primitive receiver, as
    /// lowering resolves it: only the receiver is evaluated.
    fn builtin_receiver_method(&self, object: &Expr, method: &str, args: &[Expr]) -> bool {
        let Some(receiver) = self
            .analyzer
            .retention_annotation(object)
            .and_then(|annotation| annotation.ty.as_ref())
            .map(|ty| self.analyzer.resolve_type_aliases(ty))
        else {
            return false;
        };
        let receiver = match receiver {
            TypeKind::Ref { inner } | TypeKind::MutRef { inner } => inner.node,
            other => other,
        };
        matches!(
            resolve_primitive_method(method, args, Some(&receiver)),
            Some(PrimitiveMethod::Len | PrimitiveMethod::AsStr | PrimitiveMethod::BytesAsPtr)
        )
    }

    /// `Type.method(&value, args...)`: a method with a receiver called through
    /// its type name. Lowering evaluates every positional argument, the
    /// explicit receiver first, in source order.
    fn static_receiver_call_site(
        &self,
        expression: &Expr,
        object: &Expr,
        named_args: &[(String, Expr)],
    ) -> bool {
        named_args.is_empty()
            && matches!(object.node, ExprKind::Ident(_))
            && self
                .analyzer
                .retention_annotation(object)
                .and_then(|annotation| annotation.resolved_binding.as_ref())
                .is_none_or(|binding| binding.kind == SymbolKind::TypeName)
            // The explicit receiver is recorded as the first positional actual.
            && self
                .scheduled_call_site(expression, true)
                .is_some_and(|arguments| {
                    !arguments
                        .actuals
                        .iter()
                        .any(|actual| actual.role == OwnershipArgumentRole::Receiver)
                })
    }

    /// `module.f(...)` or `Type.f(...)`: lowering evaluates no namespace operand
    /// and schedules the actuals like a direct call.
    fn namespace_call_site(&self, expression: &Expr) -> Option<&'b OwnershipCallArguments> {
        let arguments = self.scheduled_call_site(expression, false)?;
        (!arguments
            .actuals
            .iter()
            .any(|actual| actual.role == OwnershipArgumentRole::Receiver))
        .then_some(arguments)
    }

    /// Whether the resolved callee at this call site has the never type `!`:
    /// its invocation has no normal continuation.
    fn call_diverges(&self, expression: &Expr) -> bool {
        self.sites
            .and_then(|sites| sites.get(&(expression.span.start, expression.span.end)))
            .and_then(|site| site.target.as_ref())
            .and_then(|(name, _)| self.analyzer.ownership_signature_index.get(name))
            .is_some_and(|signature| signature.result == OwnershipResult::Never)
    }

    /// Argument facts for a resolved source-bodied call whose lowering follows
    /// the ordinary schedule. `receiver` selects methods or plain functions.
    fn scheduled_call_site(
        &self,
        expression: &Expr,
        receiver: bool,
    ) -> Option<&'b OwnershipCallArguments> {
        let site = self.sites?.get(&(expression.span.start, expression.span.end))?;
        let (name, _) = site.target.as_ref()?;
        let signature = self.analyzer.ownership_signature_index.get(name)?;
        let symbol = self.analyzer.resolve_symbol(name)?;
        // A pure value intrinsic is lowered as an ordinary call of its chunk.
        let pure_intrinsic = self.analyzer.pure_value_intrinsics.contains(name);
        if !(signature.has_body || pure_intrinsic)
            || signature.receiver.is_some() != receiver
            || signature.variadic.is_some()
            // These spellings still have a separate dispatch path in lowering.
            || self.analyzer.is_runtime_panic(&symbol)
            || name == "fmt.format"
            || symbol.attributes.iter().any(|attr| match attr.as_str() {
                "intrinsic" => !pure_intrinsic,
                "api" | "syscall" | "str_variadic" => true,
                _ => false,
            })
        {
            return None;
        }
        site.arguments.as_ref()
    }
    fn evaluate(
        &mut self,
        current: usize,
        expressions: &[&'a Expr],
        kind: OwnershipEvaluationKind,
        normal: usize,
        scopes: &[usize],
    ) -> FlowResult<()> {
        // Multi-input iteration regions have no shared operand schedule yet.
        if expressions.len() != 1 {
            return self.evaluate_opaque(current, expressions, kind, normal, scopes);
        }
        self.budget.charge(3, expressions[0].span)?;
        let mut pending = vec![(current, expressions[0], normal)];
        while let Some((current, expression, normal)) = pending.pop() {
            self.tick(expression.span)?;
            match expression_control(expression) {
                ExpressionControl::Opaque
                    if let ExprKind::Call {
                        callee,
                        args,
                        named_args,
                        ..
                    } = &expression.node
                        && let Some(variant) =
                            self.variant_constructor(expression, callee, named_args) =>
                {
                    let complete = self.expression_result(
                        expression.span,
                        OwnershipExpressionResult::VariantConstructor {
                            variant: variant.to_string(),
                        },
                        normal,
                        scopes,
                    )?;
                    self.budget.charge(args.len() * 3, expression.span)?;
                    let payloads = args.iter().collect();
                    self.schedule_sequence(
                        &mut pending,
                        current,
                        payloads,
                        complete,
                        scopes,
                        expression.span,
                    )?;
                }
                ExpressionControl::Opaque
                    if let ExprKind::MethodCall {
                        object,
                        method,
                        type_args,
                        args,
                        named_args,
                    } = &expression.node
                        && let Some(variant) = self.qualified_variant_constructor(
                            object, method, type_args, named_args,
                        ) =>
                {
                    let complete = self.expression_result(
                        expression.span,
                        OwnershipExpressionResult::VariantConstructor {
                            variant: variant.to_string(),
                        },
                        normal,
                        scopes,
                    )?;
                    self.budget.charge(args.len() * 3, expression.span)?;
                    self.schedule_sequence(
                        &mut pending,
                        current,
                        args.iter().collect(),
                        complete,
                        scopes,
                        expression.span,
                    )?;
                }
                ExpressionControl::Opaque
                    if let ExprKind::Call {
                        callee,
                        args,
                        named_args,
                        ..
                    } = &expression.node
                        && !args.is_empty()
                        && self.format_call(expression, callee, named_args) =>
                {
                    let key = (expression.span.start, expression.span.end);
                    match self.expansions.get(&key) {
                        Some(Some(expanded)) => {
                            let span = expression.span;
                            let invocation = self.block(scopes, span)?;
                            self.graph.blocks[invocation]
                                .events
                                .push(OwnershipFlowEvent::FormatInvoke { span });
                            self.terminate(
                                invocation,
                                OwnershipFlowTerminator::Opaque {
                                    normal,
                                    early_return: None,
                                },
                                span,
                            )?;
                            self.budget.charge(1 + expanded.args.len() * 3, span)?;
                            self.schedule_sequence(
                                &mut pending,
                                current,
                                written_format_values(expanded),
                                invocation,
                                scopes,
                                span,
                            )?;
                        }
                        Some(None) => {
                            self.evaluate_opaque(current, &[expression], kind, normal, scopes)?;
                        }
                        None => {
                            // The other arguments are evaluated like values.
                            let mut args = args.clone();
                            let template = self.format_template_slot(expression);
                            if template < args.len() {
                                args[..=template].rotate_right(1);
                            }
                            self.format_requests.push((key, args));
                            self.evaluate_opaque(current, &[expression], kind, normal, scopes)?;
                        }
                    }
                }
                ExpressionControl::Opaque
                    if let ExprKind::Call {
                        callee,
                        args,
                        named_args,
                        ..
                    } = &expression.node
                        && self.runtime_panic_call(expression, callee, named_args) =>
                {
                    // Lowering formats a literal message (when `fmt.format` is
                    // available) from its expanded template arguments, and
                    // otherwise passes the message and extra values in order.
                    let literal = args.first().is_some_and(|first| {
                        matches!(first.node, ExprKind::Literal(Literal::String(_)))
                    }) && self.analyzer.resolve_symbol("fmt.format").is_some();
                    let key = (expression.span.start, expression.span.end);
                    let operands: Option<Vec<&'a Expr>> = if literal {
                        match self.expansions.get(&key) {
                            Some(Some(expanded)) => Some(written_format_values(expanded)),
                            Some(None) => None,
                            None => {
                                self.format_requests.push((key, args.clone()));
                                None
                            }
                        }
                    } else {
                        Some(args.iter().collect())
                    };
                    let span = expression.span;
                    let invocation = self.block(scopes, span)?;
                    self.graph.blocks[invocation]
                        .events
                        .push(OwnershipFlowEvent::PanicInvoke { span });
                    self.terminate(
                        invocation,
                        OwnershipFlowTerminator::Stop {
                            exited_scopes: scopes.iter().rev().copied().collect(),
                        },
                        span,
                    )?;
                    match operands {
                        Some(operands) => {
                            self.budget.charge(1 + operands.len() * 3, span)?;
                            self.schedule_sequence(
                                &mut pending,
                                current,
                                operands,
                                invocation,
                                scopes,
                                span,
                            )?;
                        }
                        // Not yet expanded: one region, which still never returns.
                        None => {
                            self.evaluate_opaque(current, &[expression], kind, invocation, scopes)?;
                        }
                    }
                }
                ExpressionControl::Opaque
                    if let ExprKind::Call {
                        args, named_args, ..
                    }
                    | ExprKind::MethodCall {
                        args, named_args, ..
                    } = &expression.node
                        && self.foreign_call(expression, named_args) =>
                {
                    let span = expression.span;
                    let invocation = self.block(scopes, span)?;
                    self.graph.blocks[invocation]
                        .events
                        .push(OwnershipFlowEvent::ForeignInvoke { span });
                    self.terminate(
                        invocation,
                        OwnershipFlowTerminator::Opaque {
                            normal,
                            early_return: None,
                        },
                        span,
                    )?;
                    self.budget.charge(1 + args.len() * 3, span)?;
                    self.schedule_sequence(
                        &mut pending,
                        current,
                        args.iter().collect(),
                        invocation,
                        scopes,
                        span,
                    )?;
                }
                ExpressionControl::Opaque
                    if let ExprKind::Call {
                        callee,
                        args,
                        named_args,
                        ..
                    } = &expression.node
                        && self.local_value_call(callee, named_args) =>
                {
                    self.indirect_call(
                        &mut pending,
                        current,
                        args.iter().collect(),
                        expression,
                        normal,
                        scopes,
                    )?;
                }
                ExpressionControl::Opaque
                    if let ExprKind::MethodCall {
                        object,
                        method,
                        args,
                        named_args,
                        ..
                    } = &expression.node
                        && named_args.is_empty()
                        && self.method_call_site(expression, method).is_none()
                        && self.builtin_receiver_method(object, method, args) =>
                {
                    let complete = self.expression_result(
                        expression.span,
                        OwnershipExpressionResult::BuiltinMethod {
                            receiver: object.span,
                            method: method.clone(),
                        },
                        normal,
                        scopes,
                    )?;
                    self.budget.charge(3, object.span)?;
                    pending.push((current, object, complete));
                }
                ExpressionControl::Opaque
                    if let ExprKind::MethodCall {
                        object,
                        method,
                        args,
                        named_args,
                        ..
                    } = &expression.node
                        && method != "free"
                        && self.static_receiver_call_site(expression, object, named_args) =>
                {
                    let span = expression.span;
                    let invocation = self.block(scopes, span)?;
                    self.graph.blocks[invocation]
                        .events
                        .push(OwnershipFlowEvent::Invoke { span });
                    self.argument_accesses(invocation, expression)?;
                    let after_call = if self.call_diverges(expression) {
                        OwnershipFlowTerminator::Stop {
                            exited_scopes: scopes.iter().rev().copied().collect(),
                        }
                    } else {
                        OwnershipFlowTerminator::Opaque {
                            normal,
                            early_return: None,
                        }
                    };
                    self.terminate(invocation, after_call, span)?;
                    self.budget.charge(1 + args.len() * 3, span)?;
                    self.schedule_sequence(
                        &mut pending,
                        current,
                        args.iter().collect(),
                        invocation,
                        scopes,
                        span,
                    )?;
                }
                ExpressionControl::Opaque
                    if let ExprKind::MethodCall {
                        object,
                        method,
                        args,
                        named_args,
                        ..
                    } = &expression.node
                        && self.method_call_site(expression, method).is_none()
                        && self.dynamic_method_call(object, method, named_args) =>
                {
                    let operands = std::iter::once(object.as_ref()).chain(args).collect();
                    self.indirect_call(
                        &mut pending,
                        current,
                        operands,
                        expression,
                        normal,
                        scopes,
                    )?;
                }
                ExpressionControl::Opaque
                    if let ExprKind::StructInit { fields, .. } = &expression.node
                        && let Some((name, ordered)) =
                            self.struct_init_order(expression, fields) =>
                {
                    let complete = self.expression_result(
                        expression.span,
                        OwnershipExpressionResult::StructInit { name },
                        normal,
                        scopes,
                    )?;
                    self.budget.charge(ordered.len() * 3, expression.span)?;
                    self.schedule_sequence(
                        &mut pending,
                        current,
                        ordered,
                        complete,
                        scopes,
                        expression.span,
                    )?;
                }
                ExpressionControl::Opaque => {
                    let arguments = match &expression.node {
                        ExprKind::Call {
                            callee,
                            args,
                            named_args,
                            ..
                        } => self
                            .direct_call_site(expression, callee)
                            .map(|site| (site, None, args, named_args)),
                        ExprKind::MethodCall {
                            object,
                            method,
                            args,
                            named_args,
                            ..
                        } => self
                            .method_call_site(expression, method)
                            .map(|site| (site, Some(object.as_ref()), args, named_args))
                            .or_else(|| {
                                self.namespace_call_site(expression)
                                    .map(|site| (site, None, args, named_args))
                            }),
                        _ => None,
                    };
                    let arguments = match arguments {
                        Some((site, receiver, args, named_args)) => {
                            self.budget
                                .charge(1 + site.actuals.len() * 3, expression.span)?;
                            // The mapping is checked against the declaration;
                            // the arguments run in written order (asks.txt
                            // В57 -> А, plan C20dz), as code generation runs them.
                            ordered_call_arguments(
                                site.actuals
                                    .iter()
                                    .map(|arg| (&arg.role, arg.parameter_slot)),
                                args,
                                named_args,
                            )
                            .ok()
                            .map(|_| {
                                receiver
                                    .into_iter()
                                    .chain(args.iter())
                                    .chain(named_args.iter().map(|(_, value)| value))
                                    .collect::<Vec<_>>()
                            })
                        }
                        None => None,
                    };
                    if let Some(arguments) = arguments {
                        let span = expression.span;
                        let invocation = self.block(scopes, span)?;
                        self.graph.blocks[invocation]
                            .events
                            .push(OwnershipFlowEvent::Invoke { span });
                        self.argument_accesses(invocation, expression)?;
                        // A callee of type `!` never returns to this path.
                        let after_call = if self.call_diverges(expression) {
                            OwnershipFlowTerminator::Stop {
                                exited_scopes: scopes.iter().rev().copied().collect(),
                            }
                        } else {
                            OwnershipFlowTerminator::Opaque {
                                normal,
                                early_return: None,
                            }
                        };
                        self.terminate(invocation, after_call, span)?;
                        self.schedule_sequence(
                            &mut pending,
                            current,
                            arguments,
                            invocation,
                            scopes,
                            span,
                        )?;
                    } else {
                        self.evaluate_opaque(current, &[expression], kind, normal, scopes)?;
                    }
                }
                ExpressionControl::UnaryChild(operand) => {
                    let value = match &expression.node {
                        ExprKind::Unary { op, .. } => OwnershipExpressionResult::Unary {
                            op: op.clone(),
                            operand: operand.span,
                        },
                        ExprKind::Group(_) => OwnershipExpressionResult::Group(operand.span),
                        ExprKind::Cast { .. } => OwnershipExpressionResult::Cast(operand.span),
                        _ => unreachable!("shared unary-child control"),
                    };
                    let complete =
                        self.expression_result(expression.span, value, normal, scopes)?;
                    self.budget.charge(3, operand.span)?;
                    pending.push((current, operand, complete));
                }
                ExpressionControl::EagerBinary { left, right } => {
                    let ExprKind::Binary { op, .. } = &expression.node else {
                        unreachable!("shared binary control");
                    };
                    let complete = self.expression_result(
                        expression.span,
                        OwnershipExpressionResult::Binary {
                            op: op.clone(),
                            left: left.span,
                            right: right.span,
                        },
                        normal,
                        scopes,
                    )?;
                    let right_entry = self.block(scopes, right.span)?;
                    self.budget.charge(6, expression.span)?;
                    pending.push((right_entry, right, complete));
                    pending.push((current, left, right_entry));
                }
                ExpressionControl::ShortCircuit {
                    left,
                    right,
                    evaluate_right_on,
                } => {
                    let right_result = self.expression_result(
                        expression.span,
                        OwnershipExpressionResult::Truth(right.span),
                        normal,
                        scopes,
                    )?;
                    let shortcut = self.expression_result(
                        expression.span,
                        OwnershipExpressionResult::Boolean(!evaluate_right_on),
                        normal,
                        scopes,
                    )?;
                    let right_entry = self.block(scopes, right.span)?;
                    let branch = self.block(scopes, left.span)?;
                    let (then_target, else_target) = if evaluate_right_on {
                        (right_entry, shortcut)
                    } else {
                        (shortcut, right_entry)
                    };
                    self.terminate(
                        branch,
                        OwnershipFlowTerminator::Branch {
                            condition: OwnershipBranchCondition::Expression(left.span),
                            then_target,
                            else_target,
                        },
                        expression.span,
                    )?;
                    self.budget.charge(6, expression.span)?;
                    pending.push((right_entry, right, right_result));
                    pending.push((current, left, branch));
                }
                ExpressionControl::NamedAssignment { target, value, .. } => {
                    let complete = self.expression_result(
                        expression.span,
                        OwnershipExpressionResult::NamedAssignment {
                            target: target.span,
                            value: value.span,
                        },
                        normal,
                        scopes,
                    )?;
                    self.place_access(complete, target, OwnershipPlaceAccess::Write)?;
                    self.budget.charge(3, value.span)?;
                    pending.push((current, value, complete));
                }
                ExpressionControl::NamedCompoundAssignment { target, op, value } => {
                    let complete = self.expression_result(
                        expression.span,
                        OwnershipExpressionResult::NamedCompoundAssignment {
                            op: op.clone(),
                            target: target.span,
                            value: value.span,
                        },
                        normal,
                        scopes,
                    )?;
                    let value_entry = self.block(scopes, value.span)?;
                    let read = self.expression_result(
                        target.span,
                        OwnershipExpressionResult::NamedTargetRead(target.span),
                        value_entry,
                        scopes,
                    )?;
                    self.place_access(read, target, OwnershipPlaceAccess::Read)?;
                    self.place_access(complete, target, OwnershipPlaceAccess::Write)?;
                    self.terminate(
                        current,
                        OwnershipFlowTerminator::Goto {
                            target: read,
                            exited_scopes: Vec::new(),
                        },
                        target.span,
                    )?;
                    self.budget.charge(3, value.span)?;
                    pending.push((value_entry, value, complete));
                }
                ExpressionControl::NamedIncDec { target, op, prefix } => {
                    // No operand is evaluated, so the entry block holds the result.
                    self.budget.charge(4, expression.span)?;
                    self.graph.blocks[current]
                        .events
                        .push(OwnershipFlowEvent::ExpressionResult {
                            span: expression.span,
                            value: OwnershipExpressionResult::NamedIncDec {
                                op: op.clone(),
                                target: target.span,
                                prefix,
                            },
                        });
                    self.place_access(current, target, OwnershipPlaceAccess::Read)?;
                    self.place_access(current, target, OwnershipPlaceAccess::Write)?;
                    self.terminate(
                        current,
                        OwnershipFlowTerminator::Opaque {
                            normal,
                            early_return: None,
                        },
                        expression.span,
                    )?;
                }
                ExpressionControl::Match { scrutinee, arms } => {
                    let produces_value = self
                        .analyzer
                        .retention_annotation(expression)
                        .and_then(|annotation| annotation.ty.as_ref())
                        .map(|ty| !matches!(ty, TypeKind::Void));
                    let Some(produces_value) = produces_value else {
                        self.evaluate_opaque(current, &[expression], kind, normal, scopes)?;
                        continue;
                    };
                    self.budget.charge(4 + arms.len() * 8, expression.span)?;
                    let complete = self.expression_result(
                        expression.span,
                        OwnershipExpressionResult::Match { arms: arms.len() },
                        normal,
                        scopes,
                    )?;
                    // Lowering traps when a value-producing match has no
                    // matching arm; a `void` match continues.
                    let unmatched = self.block(scopes, expression.span)?;
                    let fallthrough = if produces_value {
                        OwnershipFlowTerminator::Stop {
                            exited_scopes: scopes.iter().rev().copied().collect(),
                        }
                    } else {
                        OwnershipFlowTerminator::Goto {
                            target: complete,
                            exited_scopes: Vec::new(),
                        }
                    };
                    self.terminate(unmatched, fallthrough, expression.span)?;
                    let mut next = unmatched;
                    for arm in arms.iter().rev() {
                        let body = self.block(scopes, arm.expr.span)?;
                        pending.push((body, &arm.expr, complete));
                        let accepted = match &arm.guard {
                            Some(guard) => {
                                let guard_entry = self.block(scopes, guard.span)?;
                                let guard_branch = self.block(scopes, guard.span)?;
                                self.terminate(
                                    guard_branch,
                                    OwnershipFlowTerminator::Branch {
                                        condition: OwnershipBranchCondition::Expression(guard.span),
                                        then_target: body,
                                        else_target: next,
                                    },
                                    guard.span,
                                )?;
                                pending.push((guard_entry, guard, guard_branch));
                                guard_entry
                            }
                            None => body,
                        };
                        let test = self.block(scopes, arm.span)?;
                        self.terminate(
                            test,
                            OwnershipFlowTerminator::Branch {
                                condition: OwnershipBranchCondition::MatchArm {
                                    scrutinee: scrutinee.span,
                                    arm: arm.span,
                                },
                                then_target: accepted,
                                else_target: next,
                            },
                            arm.span,
                        )?;
                        next = test;
                    }
                    pending.push((current, scrutinee, next));
                }
                ExpressionControl::ArrayLiteral(elements) => {
                    let complete = self.expression_result(
                        expression.span,
                        OwnershipExpressionResult::ArrayLiteral {
                            len: elements.len(),
                        },
                        normal,
                        scopes,
                    )?;
                    self.budget.charge(elements.len() * 3, expression.span)?;
                    self.schedule_sequence(
                        &mut pending,
                        current,
                        elements.iter().collect(),
                        complete,
                        scopes,
                        expression.span,
                    )?;
                }
                ExpressionControl::FieldRead { object } => {
                    let ExprKind::Field { name, .. } = &expression.node else {
                        unreachable!("shared field-read control");
                    };
                    let complete = self.expression_result(
                        expression.span,
                        OwnershipExpressionResult::Field {
                            object: object.span,
                            field: name.clone(),
                        },
                        normal,
                        scopes,
                    )?;
                    self.place_read(complete, expression)?;
                    self.budget.charge(3, object.span)?;
                    pending.push((current, object, complete));
                }
                ExpressionControl::IndexRead { object, index } => {
                    let complete = self.expression_result(
                        expression.span,
                        OwnershipExpressionResult::Index {
                            object: object.span,
                            index: index.span,
                        },
                        normal,
                        scopes,
                    )?;
                    self.place_read(complete, expression)?;
                    let index_entry = self.block(scopes, index.span)?;
                    self.budget.charge(6, expression.span)?;
                    pending.push((index_entry, index, complete));
                    pending.push((current, object, index_entry));
                }
                ExpressionControl::PlaceUpdate {
                    target,
                    operands,
                    value,
                    form,
                } => {
                    let reads_place = !matches!(form, PlaceUpdateForm::Assign);
                    let form = match form {
                        PlaceUpdateForm::Assign => OwnershipPlaceUpdate::Assign,
                        PlaceUpdateForm::Compound(op) => OwnershipPlaceUpdate::Compound(op.clone()),
                        PlaceUpdateForm::IncDec { op, prefix } => OwnershipPlaceUpdate::IncDec {
                            op: op.clone(),
                            prefix,
                        },
                    };
                    let complete = self.expression_result(
                        expression.span,
                        OwnershipExpressionResult::PlaceUpdate {
                            target: target.span,
                            value: value.map(|value| value.span),
                            form,
                        },
                        normal,
                        scopes,
                    )?;
                    self.place_access(complete, target, OwnershipPlaceAccess::Write)?;
                    self.budget
                        .charge(operands.len() * 3 + 6, expression.span)?;
                    // Compound and increment updates read the place after its
                    // address operands and before any value, as lowering does.
                    let mut after_operands = match value {
                        Some(value) => {
                            let value_entry = self.block(scopes, value.span)?;
                            pending.push((value_entry, value, complete));
                            value_entry
                        }
                        None => complete,
                    };
                    if reads_place {
                        after_operands = self.expression_result(
                            target.span,
                            OwnershipExpressionResult::PlaceTargetRead(target.span),
                            after_operands,
                            scopes,
                        )?;
                        self.place_access(after_operands, target, OwnershipPlaceAccess::Read)?;
                    }
                    self.schedule_sequence(
                        &mut pending,
                        current,
                        operands,
                        after_operands,
                        scopes,
                        expression.span,
                    )?;
                }
                ExpressionControl::TryOperand(operand) => {
                    let success = self.expression_result(
                        expression.span,
                        OwnershipExpressionResult::TryPayload(operand.span),
                        normal,
                        scopes,
                    )?;
                    let failure = self.block(scopes, expression.span)?;
                    self.terminate(
                        failure,
                        OwnershipFlowTerminator::Return {
                            span: expression.span,
                            kind: OwnershipReturnKind::TryFailure,
                            exited_scopes: scopes.iter().rev().copied().collect(),
                        },
                        expression.span,
                    )?;
                    let branch = self.block(scopes, expression.span)?;
                    self.terminate(
                        branch,
                        OwnershipFlowTerminator::Branch {
                            condition: OwnershipBranchCondition::TrySuccess {
                                expression: expression.span,
                                operand: operand.span,
                            },
                            then_target: success,
                            else_target: failure,
                        },
                        expression.span,
                    )?;
                    self.budget.charge(3, operand.span)?;
                    pending.push((current, operand, branch));
                }
            }
        }
        Ok(())
    }

    fn expression_result(
        &mut self,
        span: Span,
        value: OwnershipExpressionResult,
        normal: usize,
        scopes: &[usize],
    ) -> FlowResult<usize> {
        self.budget.charge(4, span)?;
        let complete = self.block(scopes, span)?;
        self.graph.blocks[complete]
            .events
            .push(OwnershipFlowEvent::ExpressionResult { span, value });
        self.terminate(
            complete,
            OwnershipFlowTerminator::Opaque {
                normal,
                early_return: None,
            },
            span,
        )?;
        Ok(complete)
    }

    fn evaluate_opaque(
        &mut self,
        current: usize,
        expressions: &[&'a Expr],
        kind: OwnershipEvaluationKind,
        normal: usize,
        scopes: &[usize],
    ) -> FlowResult<()> {
        let span = expressions
            .first()
            .map(|expression| expression.span)
            .unwrap_or(Span::new(0, 0, 0, 0));
        self.budget
            .charge(expressions.len().saturating_mul(2), span)?;
        let mut pending = expressions.to_vec();
        let mut has_try = false;
        while let Some(expr) = pending.pop() {
            self.tick(expr.span)?;
            if matches!(expr.node, ExprKind::Closure { .. }) {
                self.budget.charge(1, expr.span)?;
                self.closures.push(expr);
                // Captures happen when the closure value is created.
                let captures = self
                    .capture_places
                    .and_then(|places| places.get(&(expr.span.start, expr.span.end)))
                    .cloned()
                    .unwrap_or_default();
                for (moved, place) in captures {
                    self.budget.charge(2, expr.span)?;
                    self.graph.blocks[current]
                        .events
                        .push(OwnershipFlowEvent::Capture {
                            closure: expr.span,
                            moved,
                            place,
                        });
                }
                continue;
            }
            macro_rules! child {
                ($expression:expr) => {
                    self.expression_child(&mut pending, $expression)?
                };
            }
            match &expr.node {
                ExprKind::Try { expr } => {
                    has_try = true;
                    child!(expr);
                }
                ExprKind::Group(expr)
                | ExprKind::Spread(expr)
                | ExprKind::Unary { expr, .. }
                | ExprKind::Cast { expr, .. }
                | ExprKind::IncDec { expr, .. } => child!(expr),
                ExprKind::Binary { left, right, .. }
                | ExprKind::Assign {
                    target: left,
                    value: right,
                }
                | ExprKind::CompoundAssign {
                    target: left,
                    value: right,
                    ..
                } => {
                    child!(left);
                    child!(right);
                }
                ExprKind::Field { object, .. } => child!(object),
                ExprKind::Index { object, indices } => {
                    child!(object);
                    for index in indices {
                        child!(index);
                    }
                }
                ExprKind::Call {
                    callee,
                    args,
                    named_args,
                    ..
                } => {
                    child!(callee);
                    for argument in args {
                        child!(argument);
                    }
                    for (_, value) in named_args {
                        child!(value);
                    }
                }
                ExprKind::MethodCall {
                    object,
                    args,
                    named_args,
                    ..
                } => {
                    child!(object);
                    for argument in args {
                        child!(argument);
                    }
                    for (_, value) in named_args {
                        child!(value);
                    }
                }
                ExprKind::ArrayLit(values) => {
                    for value in values {
                        child!(value);
                    }
                }
                ExprKind::StructInit { fields, .. } => {
                    for (_, value) in fields {
                        child!(value);
                    }
                }
                ExprKind::Match { scrutinee, arms } => {
                    child!(scrutinee);
                    for arm in arms {
                        self.tick(arm.span)?;
                        if let Some(guard) = &arm.guard {
                            child!(guard);
                        }
                        child!(&arm.expr);
                    }
                }
                ExprKind::Literal(_) | ExprKind::Ident(_) => {}
                ExprKind::Closure { .. } => unreachable!(),
            }
        }
        self.graph.blocks[current]
            .events
            .push(OwnershipFlowEvent::Evaluate {
                spans: expressions
                    .iter()
                    .map(|expression| expression.span)
                    .collect(),
                kind,
                effect_free: expressions
                    .iter()
                    .all(|expression| is_effect_free_operand(expression)),
            });
        // A region that is itself a place read as a value reads it here.
        for expression in expressions {
            self.place_read(current, expression)?;
        }
        let early_return = if has_try {
            let failure = self.block(scopes, span)?;
            self.terminate(
                failure,
                OwnershipFlowTerminator::Return {
                    span,
                    kind: OwnershipReturnKind::TryFailure,
                    exited_scopes: scopes.iter().rev().copied().collect(),
                },
                span,
            )?;
            Some(failure)
        } else {
            None
        };
        self.terminate(
            current,
            OwnershipFlowTerminator::Opaque {
                normal,
                early_return,
            },
            span,
        )
    }

    fn sequence(&mut self, initial: Sequence<'a>) -> FlowResult<()> {
        let mut pending = vec![initial];
        while let Some(mut task) = pending.pop() {
            let Some(statement) = task.statements.get(task.index) else {
                self.terminate(
                    task.current,
                    OwnershipFlowTerminator::Goto {
                        target: task.next,
                        exited_scopes: task.exited,
                    },
                    self.graph.scopes[*task.scopes.last().expect("active scope")].span,
                )?;
                continue;
            };
            self.tick(statement.span)?;
            self.budget.charge(
                task.scopes.len().saturating_mul(4)
                    + task.loops.len().saturating_mul(8)
                    + task.exited.len().saturating_mul(2),
                statement.span,
            )?;
            if let StmtKind::CfgBlock { condition, .. } = &statement.node
                && !item_should_include(std::slice::from_ref(condition))
            {
                task.index += 1;
                pending.push(task);
                continue;
            }
            let current = task.current;
            self.graph.blocks[current]
                .events
                .push(OwnershipFlowEvent::Statement(statement.span));
            let next = self.block(&task.scopes, statement.span)?;
            let mut continuation = Sequence {
                statements: task.statements,
                index: task.index + 1,
                current: next,
                scopes: task.scopes.clone(),
                loops: task.loops.clone(),
                next: task.next,
                exited: task.exited.clone(),
            };
            match &statement.node {
                StmtKind::Var { value, .. } | StmtKind::Return(value) => {
                    let destination = if matches!(statement.node, StmtKind::Return(_)) {
                        let exit = self.block(&task.scopes, statement.span)?;
                        // A returned place escapes the callable at its exit.
                        if let Some(value) = value
                            && let Some((borrow, place)) = self
                                .return_places
                                .and_then(|places| places.get(&(value.span.start, value.span.end)))
                                .cloned()
                        {
                            self.budget.charge(2, value.span)?;
                            self.graph.blocks[exit]
                                .events
                                .push(OwnershipFlowEvent::Escape {
                                    value: value.span,
                                    borrow,
                                    place,
                                });
                        }
                        self.terminate(
                            exit,
                            OwnershipFlowTerminator::Return {
                                span: statement.span,
                                kind: OwnershipReturnKind::Explicit,
                                exited_scopes: task.scopes.iter().rev().copied().collect(),
                            },
                            statement.span,
                        )?;
                        exit
                    } else {
                        next
                    };
                    if let Some(value) = value {
                        self.evaluate(
                            current,
                            &[value],
                            if matches!(statement.node, StmtKind::Return(_)) {
                                OwnershipEvaluationKind::Return
                            } else {
                                OwnershipEvaluationKind::Statement
                            },
                            destination,
                            &task.scopes,
                        )?;
                    } else {
                        self.terminate(
                            current,
                            OwnershipFlowTerminator::Goto {
                                target: destination,
                                exited_scopes: Vec::new(),
                            },
                            statement.span,
                        )?;
                    }
                }
                StmtKind::Const { value, .. } | StmtKind::ExprStmt(value) => {
                    if matches!(statement.node, StmtKind::Const { .. }) {
                        self.note_closed_closure(statement.span, value);
                    }
                    self.evaluate(
                        current,
                        &[value],
                        OwnershipEvaluationKind::Statement,
                        next,
                        &task.scopes,
                    )?
                }
                StmtKind::Break | StmtKind::Continue => {
                    if let Some(context) = task.loops.last() {
                        let is_break = matches!(statement.node, StmtKind::Break);
                        let (target, depth) = if is_break {
                            (context.break_target, context.break_depth)
                        } else {
                            (context.continue_target, context.continue_depth)
                        };
                        self.terminate(
                            current,
                            OwnershipFlowTerminator::Goto {
                                target,
                                exited_scopes: task.scopes[depth..].iter().rev().copied().collect(),
                            },
                            statement.span,
                        )?;
                    } else {
                        self.terminate(
                            current,
                            OwnershipFlowTerminator::Stop {
                                exited_scopes: task.scopes.iter().rev().copied().collect(),
                            },
                            statement.span,
                        )?;
                    }
                }
                StmtKind::UnsafeBlock { body } | StmtKind::CfgBlock { body, .. } => {
                    let (scopes, entry) =
                        self.scope(&task.scopes, body.span, OwnershipFlowScopeKind::Block)?;
                    self.terminate(
                        current,
                        OwnershipFlowTerminator::Goto {
                            target: entry,
                            exited_scopes: Vec::new(),
                        },
                        statement.span,
                    )?;
                    pending.push(continuation);
                    pending.push(Sequence {
                        statements: &body.stmts,
                        index: 0,
                        current: entry,
                        exited: vec![*scopes.last().unwrap()],
                        scopes,
                        loops: task.loops,
                        next,
                    });
                    continue;
                }
                StmtKind::If {
                    condition,
                    then_block,
                    else_if,
                    else_block,
                } => {
                    pending.push(continuation);
                    self.budget
                        .charge(else_if.len().saturating_add(1), statement.span)?;
                    let cases = std::iter::once((condition, then_block))
                        .chain(else_if.iter().map(|(condition, block)| (condition, block)));
                    let mut false_target = if let Some(body) = else_block {
                        let (scopes, entry) =
                            self.scope(&task.scopes, body.span, OwnershipFlowScopeKind::Block)?;
                        pending.push(Sequence {
                            statements: &body.stmts,
                            index: 0,
                            current: entry,
                            exited: vec![*scopes.last().unwrap()],
                            scopes,
                            loops: task.loops.clone(),
                            next,
                        });
                        entry
                    } else {
                        next
                    };
                    for (condition, body) in cases.rev() {
                        self.tick(condition.span)?;
                        self.budget.charge(
                            task.scopes.len() + task.loops.len().saturating_mul(4),
                            condition.span,
                        )?;
                        let (scopes, entry) =
                            self.scope(&task.scopes, body.span, OwnershipFlowScopeKind::Block)?;
                        pending.push(Sequence {
                            statements: &body.stmts,
                            index: 0,
                            current: entry,
                            exited: vec![*scopes.last().unwrap()],
                            scopes,
                            loops: task.loops.clone(),
                            next,
                        });
                        let branch = self.block(&task.scopes, condition.span)?;
                        self.terminate(
                            branch,
                            OwnershipFlowTerminator::Branch {
                                condition: OwnershipBranchCondition::Expression(condition.span),
                                then_target: entry,
                                else_target: false_target,
                            },
                            condition.span,
                        )?;
                        let evaluation = self.block(&task.scopes, condition.span)?;
                        self.evaluate(
                            evaluation,
                            &[condition],
                            OwnershipEvaluationKind::Condition,
                            branch,
                            &task.scopes,
                        )?;
                        false_target = evaluation;
                    }
                    self.terminate(
                        current,
                        OwnershipFlowTerminator::Goto {
                            target: false_target,
                            exited_scopes: Vec::new(),
                        },
                        statement.span,
                    )?;
                    continue;
                }
                StmtKind::For { kind, body } => {
                    let (scopes, entry) =
                        self.scope(&task.scopes, statement.span, OwnershipFlowScopeKind::Loop)?;
                    self.terminate(
                        current,
                        OwnershipFlowTerminator::Goto {
                            target: entry,
                            exited_scopes: Vec::new(),
                        },
                        statement.span,
                    )?;
                    let header = self.block(&scopes, statement.span)?;
                    let exit = self.block(&scopes, statement.span)?;
                    self.terminate(
                        exit,
                        OwnershipFlowTerminator::Goto {
                            target: next,
                            exited_scopes: vec![*scopes.last().unwrap()],
                        },
                        statement.span,
                    )?;
                    let update = match kind {
                        ForLoop::CStyle {
                            update: Some(expression),
                            ..
                        } => {
                            let update = self.block(&scopes, expression.span)?;
                            self.evaluate(
                                update,
                                &[expression],
                                OwnershipEvaluationKind::LoopUpdate,
                                header,
                                &scopes,
                            )?;
                            update
                        }
                        _ => header,
                    };
                    let (body_scopes, body_entry) =
                        self.scope(&scopes, body.span, OwnershipFlowScopeKind::Block)?;
                    let mut loops = task.loops.clone();
                    loops.push(LoopContext {
                        break_target: next,
                        continue_target: update,
                        break_depth: task.scopes.len(),
                        continue_depth: scopes.len(),
                    });
                    let body_task = Sequence {
                        statements: &body.stmts,
                        index: 0,
                        current: body_entry,
                        exited: vec![*body_scopes.last().unwrap()],
                        scopes: body_scopes,
                        loops,
                        next: update,
                    };
                    let condition = match kind {
                        ForLoop::CStyle { condition, .. } | ForLoop::Cond { condition } => {
                            condition.as_ref()
                        }
                        _ => None,
                    };
                    if let Some(condition) = condition {
                        let branch = self.block(&scopes, condition.span)?;
                        self.terminate(
                            branch,
                            OwnershipFlowTerminator::Branch {
                                condition: OwnershipBranchCondition::Expression(condition.span),
                                then_target: body_entry,
                                else_target: exit,
                            },
                            condition.span,
                        )?;
                        self.evaluate(
                            header,
                            &[condition],
                            OwnershipEvaluationKind::Condition,
                            branch,
                            &scopes,
                        )?;
                    } else if matches!(kind, ForLoop::Each { .. }) {
                        self.graph.blocks[header].events.push(
                            OwnershipFlowEvent::IterationProtocol {
                                span: statement.span,
                                stage: OwnershipIterationStage::Next,
                            },
                        );
                        self.terminate(
                            header,
                            OwnershipFlowTerminator::Branch {
                                condition: OwnershipBranchCondition::IterationProtocol(
                                    statement.span,
                                ),
                                then_target: body_entry,
                                else_target: exit,
                            },
                            statement.span,
                        )?;
                    } else {
                        self.terminate(
                            header,
                            OwnershipFlowTerminator::Goto {
                                target: body_entry,
                                exited_scopes: Vec::new(),
                            },
                            statement.span,
                        )?;
                    }
                    pending.push(continuation);
                    pending.push(body_task);
                    match kind {
                        ForLoop::CStyle {
                            init: Some(init), ..
                        } => pending.push(Sequence {
                            statements: std::slice::from_ref(init.as_ref()),
                            index: 0,
                            current: entry,
                            scopes,
                            loops: task.loops,
                            next: header,
                            exited: Vec::new(),
                        }),
                        ForLoop::Each { iter, .. } => {
                            let prepare = self.block(&scopes, statement.span)?;
                            self.graph.blocks[prepare].events.push(
                                OwnershipFlowEvent::IterationProtocol {
                                    span: statement.span,
                                    stage: OwnershipIterationStage::Prepare,
                                },
                            );
                            self.terminate(
                                prepare,
                                OwnershipFlowTerminator::Goto {
                                    target: header,
                                    exited_scopes: Vec::new(),
                                },
                                statement.span,
                            )?;
                            let expressions = match iter {
                                ForIter::Iter(expression) => vec![expression.as_ref()],
                                ForIter::Range { start, end, .. } => vec![start.as_ref(), end.as_ref()],
                            };
                            self.evaluate(
                                entry,
                                &expressions,
                                OwnershipEvaluationKind::IterationInput,
                                prepare,
                                &scopes,
                            )?;
                        }
                        _ => self.terminate(
                            entry,
                            OwnershipFlowTerminator::Goto {
                                target: header,
                                exited_scopes: Vec::new(),
                            },
                            statement.span,
                        )?,
                    }
                    continue;
                }
            }
            // There is deliberately no edge into this continuation after an
            // abrupt transfer. Its source statements remain disconnected.
            continuation.current = next;
            pending.push(continuation);
        }
        Ok(())
    }
}
