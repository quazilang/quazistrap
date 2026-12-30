// Quazi Programming Language
// Copyright (c) 2026 quazilang
// SPDX-License-Identifier: 0BSD

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};


use super::type_walk::{HeldTargets, TypeQuery};
use super::*;

// ── Copy / Move classification ────────────────────────────────────────────────

// ── Per-variable ownership state ──────────────────────────────────────────────

#[derive(Debug, Clone)]
struct OwnedVar {
    binding: BindingId,
    ty: Option<TypeKind>,
    /// Some(span) → moved at that span; None → valid (not moved).
    moved_at: Option<Span>,
    /// Loop depth at declaration site (used to detect move-in-loop).
    loop_depth_at_decl: usize,
    /// First live shared loan of this root.
    shared_borrow: Option<Loan>,
    /// First live exclusive loan of this root.
    exclusive_borrow: Option<Loan>,
    /// An evaluated handle/place still needs this allocation until its
    /// surrounding operation commits. Scalar projection writes remain valid.
    pending_storage: Option<Loan>,
    /// Conservative roots of a string view or a reference used to derive one.
    view_origins: BTreeSet<ViewOrigin>,
    /// Fields moved out of this struct local (place-level partial moves).
    moved_fields: Vec<(String, Span)>,
    /// The `view_origins` contributed by each field of a struct local, when
    /// known exactly (bound from a struct literal and since changed only by
    /// direct field stores). Overwriting a field then drops what only that
    /// field held (D-038 item 6). `None`: attribution unknown.
    field_origins: Option<BTreeMap<String, BTreeSet<ViewOrigin>>>,
    /// A value reaching no `&T!` bound from a field path of a local with an
    /// exact attribution (`const o = q.a`): it holds only what that path
    /// holds (plan C20cd).
    field_copy: bool,
    /// Variables that this holder refers to exclusively and also views, or
    /// may view (`H { r: &w.a!, v: w.s.as_str() }`): a callee must not store
    /// the view through the reference. For the binding of a `match` arm: all
    /// variables whose storage it may view.
    views_targets: BTreeSet<BindingId>,
}

impl OwnedVar {
    /// A `str`, or the `&str` that `var c = "x"` declares.
    fn holds_text(&self) -> bool {
        match &self.ty {
            Some(TypeKind::Str) => true,
            Some(TypeKind::Ref { inner }) => matches!(inner.node, TypeKind::Str),
            _ => false,
        }
    }

    /// Join `other`'s view origins (the same binding on another path) into
    /// `self`, keeping the field attribution only when both paths attribute
    /// exactly over the same field paths: an origin another path stored in
    /// a different field must not stay attributed to this one.
    fn join_view_origins(&mut self, other: &OwnedVar) {
        let joined = match (self.exact_field_origins(), other.exact_field_origins()) {
            (Some(mut mine), Some(theirs)) if mine.keys().eq(theirs.keys()) => {
                for (key, origins) in theirs {
                    mine.entry(key).or_default().extend(origins);
                }
                Some(mine)
            }
            _ => None,
        };
        self.view_origins.extend(other.view_origins.iter().cloned());
        self.views_targets.extend(other.views_targets.iter().copied());
        self.field_origins = joined;
    }

    /// `field_origins` when it still describes exactly what the local holds
    /// (a branch merge or an opaque store may have added origins); a local
    /// holding nothing borrowed is trivially attributed.
    fn exact_field_origins(&self) -> Option<BTreeMap<String, BTreeSet<ViewOrigin>>> {
        let map = match &self.field_origins {
            Some(map) => map.clone(),
            None if self.view_origins.is_empty() => BTreeMap::new(),
            None => return None,
        };
        (map.values().flatten().cloned().collect::<BTreeSet<_>>() == self.view_origins).then_some(map)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum ViewOrigin {
    Owner(OwnerRoot),
    Parameter {
        slot: usize,
        reference_root: Option<OwnerRoot>,
        /// A closure's parameter (plan C20bb, C20bc): calls through `fn`
        /// values apply no summaries, so what reaches the caller through it
        /// is checked in the body and never recorded for the enclosing
        /// function.
        closure: bool,
    },
    Temporary,
    UnverifiedCall,
}

/// Part of the message of `bc_reject_assignment_of_read_reference`.
const READ_BEFORE_ASSIGNMENT: &str = "an operand evaluated before it";

/// Stable across branch clones; lexical spelling/depth alone can identify a
/// different declaration after shadowing or a scope has ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct BindingId {
    start: usize,
    end: usize,
    ordinal: usize,
}

impl BindingId {
    /// The hidden variable that holds what `for x : iterable` walks.
    fn loop_iterable(iterable: Span) -> Self {
        Self { start: iterable.start, end: iterable.end, ordinal: usize::MAX }
    }

    fn is_loop_iterable(self) -> bool {
        self.ordinal == usize::MAX
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct OwnerRoot {
    binding: BindingId,
    name: String,
    scope_depth: usize,
    /// The first field of the root a view or reference reaches (`&p.a`),
    /// as in `Loan::field`; `None` is the whole root.
    field: Option<u64>,
}

impl ViewOrigin {
    fn storage_root(&self) -> Option<&OwnerRoot> {
        match self {
            Self::Owner(root) => Some(root),
            Self::Parameter { reference_root, .. } => reference_root.as_ref(),
            Self::Temporary | Self::UnverifiedCall => None,
        }
    }
}

/// A lexical loan. Borrowed references cannot escape their declaring scope, so
/// this is a sound lower bound on their region until call-effect analysis can
/// derive smaller regions from uses.
#[derive(Debug, Clone, Copy)]
struct Loan {
    at: Span,
    scope_depth: usize,
    /// The root's first-level fields this loan covers, as a bit set over
    /// their declaration index (`&p.a` -> bit of `a`, see
    /// `Analyzer::bc_field_bit`); `None` covers the whole root. Loans of
    /// different fields of one root unite their bits (D-038).
    field: Option<u64>,
}

impl Loan {
    fn whole(at: Span, scope_depth: usize) -> Self {
        Self { at, scope_depth, field: None }
    }

    /// Widen this loan to also cover `field`.
    fn join_field(&mut self, field: Option<u64>) {
        self.field = match (self.field, field) {
            (Some(left), Some(right)) => Some(left | right),
            _ => None,
        };
    }

    /// Whether this loan covers an access to `field` of its root
    /// (`None`: the whole root).
    fn overlaps(&self, field: Option<u64>) -> bool {
        match (self.field, field) {
            (Some(left), Some(right)) => left & right != 0,
            _ => true,
        }
    }
}

/// A place whose address is taken for an exclusive borrow that starts after
/// the remaining operands, with what its root had pending before.
struct ReservedPlace {
    root: String,
    previous: Option<Loan>,
}

/// The capability a resolved direct call requires for one explicit argument.
///
/// This is deliberately derived from the declared parameter type, rather than
/// an API name or an assumption that every argument is consumed. Calls whose
/// target is opaque keep the conservative `Consume` behavior until D-014 has
/// composed effects for them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CallArgumentEffect {
    Consume,
    SharedBorrow,
    ExclusiveBorrow,
}

// ── Scoped move environment ───────────────────────────────────────────────────

/// The paths of one pass over a loop body that leave the iteration early.
#[derive(Default)]
pub(super) struct LoopExits {
    /// Owners (and fields, `p.a`) already moved when the loop was entered.
    entry_moved: BTreeSet<(BindingId, String)>,
    /// Owners declared outside the loop that a path leaving the loop (a
    /// `break`, or the loop's own exit test) leaves moved:
    /// `(binding, name, move span)`.
    breaks: Vec<(BindingId, String, Span)>,
    /// The states at `continue` statements: they join the end of the body on
    /// the back edge (before a C-style update runs).
    continues: Vec<MoveEnv>,
    /// The states at `break` statements: what outer references borrow there
    /// (`if c { a = &x; break; }`) holds after the loop (plan item 37).
    break_states: Vec<MoveEnv>,
}

/// A borrowed root and the variable (with its name) that a view or reference
/// of it was stored into.
pub(super) type StoredLoan = (BindingId, (BindingId, String));

/// The operands of the statement being checked at which loans whose
/// holders are all dead end (`MoveEnv::end_dead_loans`), keyed by span, with
/// the names the statement may still use while that operand runs.
pub(super) struct ReleasePoints {
    /// The scope depth of the statement's block.
    depth: usize,
    /// The current holders' names that later statements of the block
    /// mention.
    later: BTreeSet<String>,
    points: HashMap<(usize, usize), ReleasePoint>,
}

/// The names a statement may use while one of its operands runs.
#[derive(Default)]
struct ReleasePoint {
    /// Names of the operands that ran before it and whose values are still
    /// pending: borrows they took stay in their roots' loan records.
    pending: BTreeSet<String>,
    /// `pending`, the operands that run after it, and its own names.
    live: BTreeSet<String>,
}

/// Names one state of a `MoveEnv`: a copy is another state.
struct EnvId(u64);

impl EnvId {
    fn fresh() -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        Self(NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
    }
}

impl Clone for EnvId {
    fn clone(&self) -> Self {
        Self::fresh()
    }
}

/// The owners and the views of `match` scrutinees, each computed once in an
/// origin query. A query reads its environment and changes nothing, but it
/// asks for the scrutinee of a `match` once per arm and binding, and that
/// scrutinee may be a `match` too (plan C20ih: eight nested ones took
/// seconds). The outermost query forgets everything when it ends.
#[derive(Default)]
pub(super) struct ScrutineeOrigins {
    queries: usize,
    known: HashMap<ScrutineeKey, BTreeSet<ViewOrigin>>,
}

#[derive(PartialEq, Eq, Hash)]
struct ScrutineeKey {
    expression: (*const Expr, usize, usize),
    environment: u64,
    views: bool,
}

/// Keeps what an origin query learned until the outermost one ends.
struct OriginQuery<'a>(&'a std::cell::RefCell<ScrutineeOrigins>);

impl<'a> OriginQuery<'a> {
    fn begin(memo: &'a std::cell::RefCell<ScrutineeOrigins>) -> Self {
        memo.borrow_mut().queries += 1;
        Self(memo)
    }
}

impl Drop for OriginQuery<'_> {
    fn drop(&mut self) {
        let mut memo = self.0.borrow_mut();
        memo.queries -= 1;
        if memo.queries == 0 {
            memo.known.clear();
        }
    }
}

#[derive(Clone)]
struct MoveEnv {
    id: EnvId,
    scopes: Vec<HashMap<String, OwnedVar>>,
    loop_depth: usize,
    /// Storage-retention regions do not shorten explicit reference lifetimes.
    observation_scopes: BTreeSet<usize>,
    /// Variables currently being re-assigned (`x = f(x)`). Move-in-loop is
    /// suppressed for these because the assignment immediately re-owns the value.
    reassign_targets: std::collections::HashSet<String>,
    /// A consuming destructor owns this whole receiver while it tears down its
    /// fields. Its projections are the single pre-structural-drop exception to
    /// the ordinary partial-move rule.
    destructor_receiver: Option<String>,
    /// A bare receiver owned by the current inherent method.  A narrow return
    /// rule may transfer one of its fields only when code generation can leave
    /// the remaining structural cleanup intact.
    consuming_receiver: Option<String>,
    /// A `return self.field` checkpoint may transfer one direct field from a
    /// consumed receiver when compiler-generated structural cleanup can prove
    /// the remaining fields are still destructible.
    returning_receiver_field: Option<String>,
    capture_boundary: Option<usize>,
    /// The names the closure being checked mentions: its captures among the
    /// outer bindings (they live in its environment).
    closure_captures: BTreeSet<String>,
    /// The closure being checked runs at most once (`qo`): it may move its
    /// owned captures out. Any other closure only borrows them.
    capture_once: bool,
    /// Flow-sensitive loan regions (D-014): the local bindings that may hold
    /// a value derived from a root's loan, keyed by (root, exclusive). A loan
    /// with an entry ends after the last statement that mentions any holder;
    /// a loan without one stays lexical.
    loan_holders: BTreeMap<(BindingId, bool), BTreeSet<(BindingId, String)>>,
    /// Roots frozen by a reborrowing binding (`const q = p` of a `&T!`):
    /// their holders carry the exclusive capability itself, so the freeze
    /// outlives `q`'s scope while such a holder does.
    reborrow_freezes: BTreeSet<BindingId>,
    /// While a field projection's root is evaluated (`p` in `p.b`), the
    /// accessed first field: a loan of another field does not conflict.
    field_access: Option<u64>,
    /// Match bindings of the fields of a by-value struct with a `free` hook
    /// (binding -> the struct type): the hook destroys the whole value when
    /// the arm ends, so they cannot move out of it.
    hook_parts: BTreeMap<BindingId, String>,
    /// `...xs: Display` parameters: their texts are made by the caller for
    /// this call (D-024), so even an element borrows the frame buffer.
    display_tails: BTreeSet<BindingId>,
}

impl MoveEnv {
    fn new() -> Self {
        Self {
            id: EnvId::fresh(),
            scopes: vec![HashMap::new()],
            loop_depth: 0,
            observation_scopes: BTreeSet::new(),
            reassign_targets: std::collections::HashSet::new(),
            destructor_receiver: None,
            consuming_receiver: None,
            returning_receiver_field: None,
            capture_boundary: None,
            closure_captures: BTreeSet::new(),
            capture_once: false,
            loan_holders: BTreeMap::new(),
            reborrow_freezes: BTreeSet::new(),
            field_access: None,
            hook_parts: BTreeMap::new(),
            display_tails: BTreeSet::new(),
        }
    }

    fn for_consuming_destructor(receiver: String) -> Self {
        Self {
            destructor_receiver: Some(receiver),
            consuming_receiver: Some("self".to_string()),
            ..Self::new()
        }
    }

    fn for_consuming_receiver(receiver: String) -> Self {
        Self {
            consuming_receiver: Some(receiver),
            ..Self::new()
        }
    }

    fn allows_destructor_projection_move(&self, expr: &Expr) -> bool {
        self.destructor_receiver
            .as_deref()
            .is_some_and(|receiver| projection_root_ident(expr) == Some(receiver))
    }

    fn allows_returned_receiver_field_move(&self, expr: &Expr) -> bool {
        self.returning_receiver_field
            .as_deref()
            .is_some_and(|receiver| {
                matches!(&expr.node, ExprKind::Field { object, .. }
                if matches!(&object.node, ExprKind::Ident(name) if name == receiver))
            })
    }

    fn enter_scope(&mut self) {
        self.scopes.push(HashMap::new());
    }

    fn release_reserved_place(&mut self, place: ReservedPlace) {
        if let Some(variable) = self.lookup_mut(&place.root) {
            variable.pending_storage = place.previous;
        }
    }

    fn enter_observation_scope(&mut self) {
        self.enter_scope();
        self.observation_scopes
            .insert(self.scopes.len().saturating_sub(1));
    }

    fn reference_loan_depth(&self) -> usize {
        let mut depth = self.scopes.len().saturating_sub(1);
        while self.observation_scopes.contains(&depth) {
            depth = depth.saturating_sub(1);
        }
        depth
    }

    fn mark_reference_borrowed(&mut self, name: &str, at: Span, exclusive: bool, field: Option<u64>) {
        let depth = self.reference_loan_depth();
        if exclusive {
            self.mark_exclusive_borrowed_field(name, at, field);
        } else {
            self.mark_shared_borrowed_field(name, at, field);
        }
        if let Some(root) = self.owner_root(name)
            && let Some(variable) = self.root_mut(&root)
        {
            let loan = if exclusive {
                &mut variable.exclusive_borrow
            } else {
                &mut variable.shared_borrow
            };
            if let Some(loan) = loan {
                loan.scope_depth = loan.scope_depth.min(depth);
            }
        }
    }

    /// Every live shared/exclusive loan: (root, exclusive) → (name, start).
    /// Every live loan, including the field it covers: widening a field loan
    /// to the whole root is a change (loop back edges recheck on it).
    /// The views and references of `root` each variable holds, by holder.
    fn holders_of(&self, root: BindingId) -> BTreeMap<BindingId, BTreeSet<ViewOrigin>> {
        let mut holders = BTreeMap::new();
        for scope in &self.scopes {
            for var in scope.values() {
                let origins: BTreeSet<ViewOrigin> = var
                    .view_origins
                    .iter()
                    .filter(|origin| origin.storage_root().is_some_and(|held| held.binding == root))
                    .cloned()
                    .collect();
                if !origins.is_empty() {
                    holders.insert(var.binding, origins);
                }
            }
        }
        holders
    }

    /// Every variable in scope.
    fn variables(&self) -> Vec<OwnerRoot> {
        let mut variables = Vec::new();
        for (scope_depth, scope) in self.scopes.iter().enumerate() {
            for (name, variable) in scope {
                variables.push(OwnerRoot { binding: variable.binding, name: name.clone(), scope_depth, field: None });
            }
        }
        variables
    }

    /// The variables whose exclusive loans `holder` is known to hold.
    fn exclusively_lent_to(&self, holder: BindingId) -> Vec<OwnerRoot> {
        let mut lent = self.variables();
        lent.retain(|root| {
            self.loan_holders
                .get(&(root.binding, true))
                .is_some_and(|holders| holders.iter().any(|(binding, _)| *binding == holder))
        });
        lent
    }

    fn loan_snapshot(&self) -> BTreeMap<(BindingId, bool), (String, Span, Option<u64>)> {
        let mut loans = BTreeMap::new();
        for scope in &self.scopes {
            for (name, var) in scope {
                if let Some(loan) = var.shared_borrow {
                    loans.insert((var.binding, false), (name.clone(), loan.at, loan.field));
                }
                if let Some(loan) = var.exclusive_borrow {
                    loans.insert((var.binding, true), (name.clone(), loan.at, loan.field));
                }
            }
        }
        loans
    }

    /// After `stmt`: a loan it created is held by the local bindings it
    /// mentions; a statement that mentions a root or a holder makes its other
    /// locals holders too (they may now carry a derived reference or view).
    /// Holders declared in this block and not mentioned by `rest` are done;
    /// a loan left without holders ends here.
    /// Roots whose loans `binding` holds, transitively: the chain of
    /// capabilities a reborrow was taken from.
    fn lenders_of(&self, binding: BindingId) -> BTreeSet<BindingId> {
        let mut lenders = BTreeSet::new();
        let mut pending = vec![binding];
        while let Some(holder) = pending.pop() {
            for ((root, _), holders) in &self.loan_holders {
                if holders.iter().any(|(candidate, _)| *candidate == holder) && lenders.insert(*root) {
                    pending.push(*root);
                }
            }
        }
        lenders.remove(&binding);
        lenders
    }

    fn track_loan_holders(
        &mut self,
        stmt: &Stmt,
        local_later: &BTreeSet<String>,
        total_later: &BTreeSet<String>,
        before: &BTreeMap<(BindingId, bool), (String, Span, Option<u64>)>,
        depth: usize,
        receiver_may_store: &dyn Fn(&Expr) -> bool,
        closed_function_value: &dyn Fn(&TypeKind) -> bool,
        may_hold_borrows: &dyn Fn(&TypeKind) -> bool,
        is_aggregate: &dyn Fn(&TypeKind) -> bool,
        holds_no_reference_slot: &dyn Fn(&TypeKind) -> bool,
        holds_text_slot: &dyn Fn(&TypeKind) -> bool,
        stored: &BTreeSet<StoredLoan>,
    ) {
        // Only locals a statement can store a reference or view into become
        // holders: those it declares or assigns, method receivers that may
        // store an argument, and `&x!` operands. Plain reads cannot.
        let mut read_names = Vec::new();
        collect_stmt_identifiers(stmt, &mut read_names);
        // A call through a C function pointer is an opaque boundary (D-014).
        // A Quazi `fn` value can keep a borrowed argument only in its result
        // or another argument, the holders tracked below: a named target
        // stores nowhere else, and a closure's captures are fixed when it is
        // created (one holding `&T!` cannot store borrows at all, D-038
        // item 8), so its loans end like a direct call's.
        let _ = closed_function_value;
        let opaque = read_names.iter().any(|name| {
            self.lookup(name)
                .is_some_and(|var| var.ty.as_ref().is_some_and(|ty| matches!(ty, TypeKind::CFn { .. })))
        });
        let read: BTreeSet<BindingId> = read_names
            .iter()
            .filter_map(|name| self.lookup(name).map(|var| var.binding))
            .collect();
        let mut names = Vec::new();
        let mut arguments = Vec::new();
        collect_stmt_sinks(stmt, &mut names, &mut arguments, receiver_may_store);
        // A variable passed to a call can be stored through when it is an
        // exclusive reference or holds exclusive loans (D-037).
        for name in arguments {
            let Some(var) = self.lookup(&name) else {
                continue;
            };
            let exclusive_reference = var.ty.as_ref().is_some_and(|ty| matches!(ty, TypeKind::MutRef { .. }));
            let holds_exclusive = var.view_origins.iter().any(|origin| {
                origin
                    .storage_root()
                    .is_some_and(|root| self.root(root).is_some_and(|root| root.exclusive_borrow.is_some()))
            });
            if exclusive_reference || holds_exclusive {
                names.push(name);
            }
        }
        // Holders are identified by binding, so a shadowing declaration in a
        // nested block never stands in for them. A mention resolves to the
        // binding visible after the statement; a scalar cannot carry a
        // reference or a view.
        let mut mentioned: BTreeSet<(BindingId, String)> = BTreeSet::new();
        let mut reference_sinks: BTreeSet<BindingId> = BTreeSet::new();
        for name in names {
            let Some(var) = self.lookup(&name) else {
                continue;
            };
            // A value that cannot hold a borrow (a scalar, a `Copy` struct
            // of numbers) never carries a loan (review 2026-12-09: `const c
            // = *r;` kept `r`'s referent borrowed).
            let ty = var.ty.as_ref();
            let scalar = ty.is_some_and(|ty| is_scalar_kind(ty) || !may_hold_borrows(ty));
            if !scalar {
                if ty.is_some_and(|ty| matches!(ty, TypeKind::Ref { .. } | TypeKind::MutRef { .. })) {
                    reference_sinks.insert(var.binding);
                }
                mentioned.insert((var.binding, name));
            }
        }
        // Bindings this statement declares as a copy of an aggregate
        // (struct, enum, fixed array) out of a reference (`const c = *r;`).
        // Only for an aggregate does the reference's origin name the
        // referent itself, so the copy's origins are what it holds; a `str`
        // or reference copied out of `&s` has origins that skip `s` (they
        // name `s`'s owner), so it keeps the conservative holder rule
        // (review 2026-12-13: `const c = *r` with `r = &s`, `s: str`).
        let deref_copies: BTreeMap<BindingId, BTreeSet<ViewOrigin>> = match &stmt.node {
            StmtKind::Var { name, value: Some(value), .. } | StmtKind::Const { name, value, .. }
                if matches!(strip_groups(value).node, ExprKind::Unary { op: UnaryOpKind::Deref, .. }) =>
            {
                self.lookup(name)
                    .filter(|var| {
                        var.ty.as_ref().is_some_and(is_aggregate)
                    })
                    .map(|var| (var.binding, var.view_origins.clone()))
                    .into_iter()
                    .collect()
            }
            // A value copied from a field of a local whose fields' origins
            // are known exactly (`const o = q.a`, `q.p`, `q.r`), a `str`
            // field through a storage-free reference (`r.inner.text`,
            // `self.toks.get_ref(i).text`), or a `str` element copied from a
            // built-in container (`a.get(0)`, `h.names[0]`) holds only what
            // its origins name, never the container/holder itself (plans
            // C20cd, C20cc, C20dk, C20dl). Not a value reaching `&T!`
            // (`field_copy` is false for it).
            StmtKind::Var { name, value: Some(_), .. } | StmtKind::Const { name, .. }
                if self.lookup(name).is_some_and(|var| var.field_copy) =>
            {
                self.lookup(name)
                    .map(|var| (var.binding, var.view_origins.clone()))
                    .into_iter()
                    .collect()
            }
            _ => BTreeMap::new(),
        };
        // A value that cannot hold a reference variable's slot (`const q =
        // *pp` with `pp = &r`, `r = &x`, or `const q = pick(&r)`, `q:
        // &String`) is never a pointer into `r`: it holds every loan except
        // loans of shared reference variables such as `r` itself, whose
        // rebinding never touches what they referred to (plans C20ao, C20g).
        // A loan of an exclusive reference `r` was reborrowed from (`r =
        // p.get_ref(0)`, `p = &h!`) stays (review of C20ao). A copied `&&T`
        // (`*ppp`) may point at a reference variable and keeps its loan.
        let reference_copies: BTreeSet<BindingId> = match &stmt.node {
            StmtKind::Var { name, value: Some(_), .. } | StmtKind::Const { name, .. } => self
                .lookup(name)
                .filter(|var| var.ty.as_ref().is_some_and(holds_no_reference_slot))
                .map(|var| var.binding)
                .into_iter()
                .collect(),
            _ => BTreeSet::new(),
        };
        // `var c = "x"` is a `&str`, and a `K { r: &c! }` with `r: &str!`
        // points at the variable itself.
        let text_slot = match &stmt.node {
            StmtKind::Var { name, value: Some(_), .. } | StmtKind::Const { name, .. } => {
                self.lookup(name).and_then(|var| var.ty.as_ref()).is_some_and(holds_text_slot)
            }
            _ => false,
        };
        let shared_reference_roots: BTreeSet<BindingId> = self
            .scopes
            .iter()
            .flat_map(|scope| scope.values())
            .filter(|var| {
                var.ty.as_ref().is_some_and(|ty| {
                    matches!(ty, TypeKind::Ref { inner } if !(text_slot && matches!(inner.node, TypeKind::Str)))
                })
            })
            .map(|var| var.binding)
            .collect();
        let in_scope: BTreeSet<BindingId> =
            self.scopes.iter().flat_map(|scope| scope.values()).map(|var| var.binding).collect();
        let now = self.loan_snapshot();
        // Storing through a reference (`r.push(view)` with `r = &arr!`) stores
        // into its referent: the roots a reference sink borrows become sinks
        // too, until no new root appears.
        loop {
            let mut added = false;
            for (key, (root, _, _)) in &now {
                // An exclusive loan held by a mentioned holder (`w` with
                // `w.r = &rr!`) is reached as well: a store through the
                // holder lands in `rr` (D-037).
                let reached = self.loan_holders.get(key).is_some_and(|holders| {
                    holders.iter().any(|(holder, _)| {
                        reference_sinks.contains(holder)
                            || (key.1 && mentioned.iter().any(|(binding, _)| binding == holder))
                    })
                });
                if reached && mentioned.insert((key.0, root.clone())) {
                    added = true;
                }
            }
            if !added {
                break;
            }
        }
        for (key, (_, at, field)) in &now {
            // A loan widened to more fields is fresh too: this statement's
            // locals now hold part of it.
            let fresh = before
                .get(key)
                .is_none_or(|(_, previous, previous_field)| previous != at || previous_field != field);
            // A call through a function value is an opaque boundary (D-014):
            // its new loans stay lexical.
            if fresh && opaque {
                self.loan_holders.remove(key);
                continue;
            }
            // A root the loan's own root was borrowed from (`p` reborrows
            // `r`, `q` reborrows `p`) is reached through the same holders
            // but cannot hold a loan on its reborrow. The lenders are only a
            // guess while this statement's own loans are being attributed: a
            // variable whose origins name the root does hold the loan
            // (`f(&s!, &t!)` storing `t`'s view of `o` into `s`, plan C20jh).
            let lenders = self.lenders_of(key.0);
            // A variable never holds a loan of itself: a view of it stored
            // into it is an error, and a reference copied from one of its
            // fields to another (`s.q = s.r`) does not refer to it. A variable
            // of a block that has ended holds nothing.
            let stored_here: Vec<(BindingId, String)> = stored
                .iter()
                .filter(|(root, holder)| *root == key.0 && holder.0 != *root && in_scope.contains(&holder.0))
                .map(|(_, holder)| holder.clone())
                .collect();
            let holders: BTreeSet<(BindingId, String)> = mentioned
                .iter()
                .filter(|(binding, _)| {
                    *binding != key.0 && (!lenders.contains(binding) || self.origins_name(*binding, key.0))
                })
                // A `Copy` value copied out of a reference (`const c = *r`)
                // holds what the referent holds, never a loan of the referent
                // itself: it joins only loans of the roots its origins name
                // (plan C12).
                .filter(|(binding, _)| {
                    deref_copies.get(binding).is_none_or(|origins| {
                        origins.iter().any(|origin| origin.storage_root().is_some_and(|root| root.binding == key.0))
                    })
                })
                .filter(|(binding, _)| !reference_copies.contains(binding) || !shared_reference_roots.contains(&key.0))
                .cloned()
                // A call may store a view into a variable that the statement
                // does not mention (`const q = &c!; st(H { r: q, v: t })`).
                .chain(stored_here.clone())
                .collect();
            // A loan that already lived before this statement and only
            // widened (`const v = arr[0].as_str(); arr[1].len();`) keeps its
            // earlier holders: they still hold the first field (review of
            // plan C20dj: replacing them ended `v`'s loan).
            let widened = before.contains_key(key) && self.loan_holders.contains_key(key);
            if fresh && widened {
                self.loan_holders.get_mut(key).expect("tracked loan").extend(holders);
            } else if fresh {
                self.loan_holders.insert(*key, holders);
            } else if let Some(existing) = self.loan_holders.get_mut(key)
                && read.iter().any(|binding| {
                    *binding == key.0 || existing.iter().any(|(holder, _)| holder == binding)
                })
            {
                existing.extend(holders);
            } else if let Some(existing) = self.loan_holders.get_mut(key) {
                existing.extend(stored_here);
            }
        }
        let declared_here: BTreeSet<BindingId> =
            self.scopes[depth].values().map(|var| var.binding).collect();
        let min_depth = self.capture_boundary.unwrap_or(1);
        let releasable: BTreeSet<BindingId> = self
            .scopes
            .iter()
            .skip(min_depth)
            .flat_map(|scope| scope.values().map(|var| var.binding))
            .collect();
        let mut ended = Vec::new();
        let mut dead_holders = Vec::new();
        for (key, holders) in self.loan_holders.iter_mut() {
            if !now.contains_key(key) {
                continue;
            }
            holders.retain(|(binding, name)| {
                let keep = if declared_here.contains(binding) {
                    local_later.contains(name)
                } else if releasable.contains(binding) {
                    total_later.contains(name)
                } else {
                    true
                };
                if !keep {
                    dead_holders.push((*binding, name.clone()));
                }
                keep
            });
            if holders.is_empty() {
                ended.push(*key);
            }
        }
        for key in ended {
            self.end_loan(key);
        }
        // A dead holder that is itself borrowed (`const r = &w;` with `w`
        // holding a view of `t`, then `w` only overwritten) is still read
        // through that borrow (`const c = *r`): it keeps naming what it holds
        // (its loans moved to the borrowing reference, which holds them too).
        let borrowed = self.borrowed_bindings();
        for (binding, name) in dead_holders {
            if borrowed.contains(&binding) {
                continue;
            }
            for scope in &mut self.scopes {
                if let Some(var) = scope.get_mut(&name)
                    && var.binding == binding
                {
                    var.view_origins.clear();
                }
            }
        }
    }

    /// Release loans and view origins held only by local bindings (at or above
    /// `capture_boundary`, never function parameters) that are dead on the
    /// path about to be checked (`!live.contains(name)`). Used between an `if`
    /// condition and its branches (plan C20di) and in `match` arms that bind
    /// nothing (plan C20dm).
    fn release_dead_holders(&mut self, live: &BTreeSet<String>) {
        let min_depth = self.capture_boundary.unwrap_or(1);
        let dead: Vec<(BindingId, usize, String)> = self
            .scopes
            .iter()
            .enumerate()
            .skip(min_depth)
            .flat_map(|(depth, scope)| {
                scope
                    .iter()
                    .filter(|(name, _)| !live.contains(*name))
                    .map(move |(name, var)| (var.binding, depth, name.clone()))
            })
            .collect();
        for (binding, depth, name) in dead {
            self.forget_holder(binding);
            // A borrowed holder is still read through its borrow.
            if let Some(var) = self.scopes[depth].get_mut(&name)
                && var.shared_borrow.is_none()
                && var.exclusive_borrow.is_none()
            {
                var.view_origins.clear();
            }
        }
    }

    /// Clear `pending_storage` observation loans created at `min_scope_depth`
    /// or deeper (plan C20dm: `match` arms binding nothing).
    fn clear_pending_storage_from(&mut self, min_scope_depth: usize) {
        for scope in &mut self.scopes {
            for var in scope.values_mut() {
                if var
                    .pending_storage
                    .is_some_and(|loan| loan.scope_depth >= min_scope_depth)
                {
                    var.pending_storage = None;
                }
            }
        }
    }

    /// The bindings a live shared or exclusive loan currently borrows.
    fn borrowed_bindings(&self) -> BTreeSet<BindingId> {
        self.scopes
            .iter()
            .flat_map(|scope| scope.values())
            .filter(|var| var.shared_borrow.is_some() || var.exclusive_borrow.is_some())
            .map(|var| var.binding)
            .collect()
    }

    /// Whether the variable `holder` holds a view of or reference to `root`.
    fn origins_name(&self, holder: BindingId, root: BindingId) -> bool {
        self.scopes.iter().flat_map(|scope| scope.values()).any(|var| {
            var.binding == holder
                && var
                    .view_origins
                    .iter()
                    .any(|origin| origin.storage_root().is_some_and(|owner| owner.binding == root))
        })
    }

    /// Whether any live variable's `view_origins` still references `binding`.
    fn any_view_origin_names(&self, binding: BindingId) -> bool {
        self.scopes.iter().any(|scope| {
            scope.values().any(|var| {
                var.view_origins
                    .iter()
                    .any(|origin| origin.storage_root().is_some_and(|root| root.binding == binding))
            })
        })
    }

    /// `holder` is overwritten: it no longer holds any loan, and loans
    /// nothing else holds end. Lexical loans (no holder record) stay.
    fn forget_holder(&mut self, holder: BindingId) {
        let mut ended = Vec::new();
        for (key, holders) in self.loan_holders.iter_mut() {
            let before = holders.len();
            holders.retain(|(binding, _)| *binding != holder);
            if holders.is_empty() && before > 0 {
                ended.push(*key);
            }
        }
        for key in ended {
            if !self.pass_loan_on(key, holder) {
                self.end_loan(key);
            }
        }
    }

    /// The last recorded holder of a loan lets it go. Holders are recorded
    /// where a statement ends, so a variable bound within the statement
    /// (`f((q = r).n, (r = &b).n, q)`) or by a loop header holds the loan
    /// without a record: its origins name the root. Such variables take it.
    fn pass_loan_on(&mut self, key: (BindingId, bool), from: BindingId) -> bool {
        let heirs: BTreeSet<(BindingId, String)> = self
            .scopes
            .iter()
            .flatten()
            .filter(|(_, var)| {
                var.binding != from
                    && var.binding != key.0
                    && var.view_origins.iter().any(|origin| origin.storage_root().is_some_and(|root| root.binding == key.0))
            })
            .map(|(name, var)| (var.binding, name.clone()))
            .collect();
        let passed = !heirs.is_empty();
        if passed {
            self.loan_holders.insert(key, heirs);
        }
        passed
    }

    /// The hidden variable `holder` of a `for` statement holds every loan of
    /// `roots` that ends with its holders.
    fn hold_through_loop(&mut self, holder: BindingId, roots: &BTreeSet<ViewOrigin>) {
        let roots: BTreeSet<BindingId> = roots.iter().filter_map(|origin| origin.storage_root()).map(|root| root.binding).collect();
        for ((root, _), holders) in self.loan_holders.iter_mut() {
            if roots.contains(root) {
                holders.insert((holder, "<iterable>".to_string()));
            }
        }
    }

    /// At a loop's back edge: point the origins of bindings declared
    /// outside the loop (scopes below `loop_depth`) that name a root of the
    /// body (scope `loop_depth` or deeper) at a binding that never exists,
    /// so the next iteration finds them unavailable even where the body
    /// declares the same local again. True when any was found.
    fn kill_body_origins(&mut self, loop_depth: usize) -> bool {
        let mut found = false;
        let kill = |origin: &mut ViewOrigin, found: &mut bool| {
            let root = match origin {
                ViewOrigin::Owner(root) => Some(root),
                ViewOrigin::Parameter { reference_root, .. } => reference_root.as_mut(),
                ViewOrigin::Temporary | ViewOrigin::UnverifiedCall => None,
            };
            if let Some(root) = root
                && root.scope_depth >= loop_depth
            {
                root.binding.ordinal = usize::MAX;
                *found = true;
            }
        };
        for scope in self.scopes.iter_mut().take(loop_depth) {
            for var in scope.values_mut() {
                let mut origins: Vec<ViewOrigin> = std::mem::take(&mut var.view_origins).into_iter().collect();
                for origin in &mut origins {
                    kill(origin, &mut found);
                }
                var.view_origins = origins.into_iter().collect();
            }
        }
        found
    }

    /// End the loan `(root, exclusive)`: its holders are dead.
    fn end_loan(&mut self, (binding, exclusive): (BindingId, bool)) {
        self.loan_holders.remove(&(binding, exclusive));
        for scope in &mut self.scopes {
            for var in scope.values_mut() {
                if var.binding == binding {
                    if exclusive {
                        var.exclusive_borrow = None;
                    } else {
                        var.shared_borrow = None;
                    }
                }
            }
        }
    }

    /// Inside a statement, at a release point (`ReleasePoints`): end each
    /// loan whose holders are all plain references declared in the
    /// statement's block at `depth` that neither the rest of the statement
    /// (`live`) nor a later statement of the block (`later`) mentions. The
    /// statement-level rule (`track_loan_holders`) ends the same loans after
    /// the statement; this ends them before the operand that runs next
    /// (`take(r) + take(p)` with `r` reborrowed from `p`).
    /// A root that a pending operand mentions keeps its loans: the same
    /// record holds the borrows that operand may have taken
    /// (`f(x.as_str(), rl(r) + eat(x))` keeps `x` borrowed by the view).
    fn end_dead_loans(&mut self, depth: usize, point: &ReleasePoint, later: &BTreeSet<String>) {
        let Some(scope) = self.scopes.get(depth) else {
            return;
        };
        let declared: BTreeMap<BindingId, bool> = scope
            .values()
            .map(|var| {
                let reference = var.ty.as_ref().is_some_and(|ty| matches!(ty, TypeKind::Ref { .. } | TypeKind::MutRef { .. }));
                (var.binding, reference)
            })
            .collect();
        let now = self.loan_snapshot();
        let dead: Vec<(BindingId, bool)> = self
            .loan_holders
            .iter()
            .filter(|(key, holders)| {
                now.get(key).is_some_and(|(root, _, _)| !point.pending.contains(root))
                    && !holders.is_empty()
                    && holders.iter().all(|(holder, name)| {
                        declared.get(holder) == Some(&true) && !point.live.contains(name) && !later.contains(name)
                    })
            })
            .map(|(key, _)| *key)
            .collect();
        for key in dead {
            self.end_loan(key);
        }
    }

    /// Drop holder entries whose loan has ended.
    fn prune_loan_holders(&mut self) {
        let live = self.loan_snapshot();
        self.loan_holders.retain(|key, _| live.contains_key(key));
    }

    fn exit_scope(&mut self) {
        let exiting_depth = self.scopes.len().saturating_sub(1);
        self.observation_scopes.remove(&exiting_depth);
        self.scopes.pop();
        // A reborrow freeze taken in the exiting scope survives while a
        // holder in an outer scope may still carry the capability
        // (`if c { const q = p; h.p = q; }` leaves `p` reborrowed through
        // `h`): it then ends with that holder.
        let surviving: BTreeMap<BindingId, usize> = self
            .scopes
            .iter()
            .enumerate()
            .flat_map(|(depth, scope)| scope.values().map(move |var| (var.binding, depth)))
            .collect();
        let holder_depth = |key: (BindingId, bool)| {
            if !key.1 || !self.reborrow_freezes.contains(&key.0) {
                return None;
            }
            self.loan_holders
                .get(&key)
                .into_iter()
                .flatten()
                .filter_map(|(holder, _)| surviving.get(holder).copied())
                .min()
        };
        let mut kept: Vec<((BindingId, bool), usize)> = Vec::new();
        for scope in &self.scopes {
            for variable in scope.values() {
                for (exclusive, loan) in [(false, variable.shared_borrow), (true, variable.exclusive_borrow)] {
                    if let Some(loan) = loan
                        && loan.scope_depth >= exiting_depth
                        && let Some(depth) = holder_depth((variable.binding, exclusive))
                    {
                        kept.push(((variable.binding, exclusive), depth));
                    }
                }
            }
        }
        for scope in &mut self.scopes {
            for variable in scope.values_mut() {
                for (exclusive, loan) in [(false, &mut variable.shared_borrow), (true, &mut variable.exclusive_borrow)] {
                    if let Some(active) = loan.as_mut()
                        && active.scope_depth >= exiting_depth
                    {
                        match kept.iter().find(|(key, _)| *key == (variable.binding, exclusive)) {
                            Some((_, depth)) => active.scope_depth = *depth,
                            None => *loan = None,
                        }
                    }
                }
                if variable
                    .pending_storage
                    .is_some_and(|loan| loan.scope_depth >= exiting_depth)
                {
                    variable.pending_storage = None;
                }
            }
        }
    }

    fn declare(&mut self, name: String, ty: Option<TypeKind>, span: Span, ordinal: usize) {
        let depth = self.loop_depth;
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(
                name,
                OwnedVar {
                    binding: BindingId {
                        start: span.start,
                        end: span.end,
                        ordinal,
                    },
                    ty,
                    moved_at: None,
                    loop_depth_at_decl: depth,
                    shared_borrow: None,
                    exclusive_borrow: None,
                    pending_storage: None,
                    view_origins: BTreeSet::new(),
                    moved_fields: Vec::new(),
                    field_origins: None,
                    field_copy: false,
                    views_targets: BTreeSet::new(),
                },
            );
        }
    }

    fn lookup(&self, name: &str) -> Option<&OwnedVar> {
        for scope in self.scopes.iter().rev() {
            if let Some(v) = scope.get(name) {
                return Some(v);
            }
        }
        None
    }

    fn binding_depth(&self, name: &str) -> Option<usize> {
        self.scopes
            .iter()
            .rposition(|scope| scope.contains_key(name))
    }

    fn owner_root(&self, name: &str) -> Option<OwnerRoot> {
        let scope_depth = self.binding_depth(name)?;
        Some(OwnerRoot {
            binding: self.scopes[scope_depth].get(name)?.binding,
            name: name.to_string(),
            scope_depth,
            field: None,
        })
    }

    fn root(&self, root: &OwnerRoot) -> Option<&OwnedVar> {
        self.scopes
            .get(root.scope_depth)?
            .get(&root.name)
            .filter(|var| var.binding == root.binding)
    }

    fn root_mut(&mut self, root: &OwnerRoot) -> Option<&mut OwnedVar> {
        self.scopes
            .get_mut(root.scope_depth)?
            .get_mut(&root.name)
            .filter(|var| var.binding == root.binding)
    }

    fn set_view_origins(&mut self, name: &str, origins: BTreeSet<ViewOrigin>) {
        if let Some(depth) = self.binding_depth(name) {
            let variable = self.scopes[depth].get_mut(name).expect("binding exists");
            variable.view_origins = origins;
            variable.field_origins = None;
        }
    }

    /// `holder` no longer holds anything borrowed from `root`: it stops being
    /// a holder of `root`'s loans, which end once nothing else holds them.
    /// A lexical loan (no holder record) is kept.
    fn release_holder(&mut self, root: &OwnerRoot, holder: BindingId) {
        for exclusive in [false, true] {
            let key = (root.binding, exclusive);
            let Some(holders) = self.loan_holders.get_mut(&key) else {
                continue;
            };
            holders.retain(|(binding, _)| *binding != holder);
            if holders.is_empty() && !self.pass_loan_on(key, holder) {
                self.loan_holders.remove(&key);
                if let Some(variable) = self.root_mut(root) {
                    if exclusive {
                        variable.exclusive_borrow = None;
                    } else {
                        variable.shared_borrow = None;
                    }
                }
            }
        }
    }

    fn lookup_mut(&mut self, name: &str) -> Option<&mut OwnedVar> {
        self.scopes.iter_mut().rev().find_map(|scope| scope.get_mut(name))
    }

    fn mark_moved(&mut self, name: &str, at: Span) {
        for scope in self.scopes.iter_mut().rev() {
            if let Some(v) = scope.get_mut(name) {
                v.moved_at = Some(at);
                return;
            }
        }
    }

    /// Keep `root` borrowed while a holder declared at `depth` lives; an
    /// exclusive capability stored in the holder freezes the root entirely.
    fn extend_holder_loan(&mut self, root: &OwnerRoot, exclusive: bool, at: Span, depth: usize) {
        if let Some(variable) = self.root_mut(root) {
            // Nothing refers to a text variable but the `&c!` that lent it.
            let exclusive = exclusive || (variable.exclusive_borrow.is_some() && variable.holds_text());
            if exclusive {
                variable.field_origins = None;
            }
            let loan = if exclusive {
                &mut variable.exclusive_borrow
            } else {
                &mut variable.shared_borrow
            };
            match loan {
                Some(loan) => {
                    loan.scope_depth = loan.scope_depth.min(depth);
                    loan.join_field(root.field);
                }
                None => *loan = Some(Loan { field: root.field, ..Loan::whole(at, depth) }),
            }
        }
    }

    /// A loop body is checked in one pass (two when a borrow is carried):
    /// views may move between fields over later iterations (`h.g = h.f;
    /// h.f = h.e;`), so no field attribution survives into a loop (review
    /// of plan C20cc).
    fn forget_field_origins(&mut self) {
        for scope in &mut self.scopes {
            for var in scope.values_mut() {
                var.field_origins = None;
            }
        }
    }

    fn mark_shared_borrowed_field(&mut self, name: &str, at: Span, field: Option<u64>) {
        let scope_depth = self.scopes.len().saturating_sub(1);
        if let Some(variable) = self.lookup_mut(name) {
            match &mut variable.shared_borrow {
                Some(loan) => loan.join_field(field),
                loan @ None => *loan = Some(Loan { field, ..Loan::whole(at, scope_depth) }),
            }
        }
    }

    fn mark_exclusive_borrowed_field(&mut self, name: &str, at: Span, field: Option<u64>) {
        let scope_depth = self.scopes.len().saturating_sub(1);
        if let Some(variable) = self.lookup_mut(name) {
            // Through `&h!` (`mv(&h!)`, `h.i.mv()`) views may move between
            // fields without a new origin: the attribution is no longer
            // known (review of plan C20cc).
            variable.field_origins = None;
            match &mut variable.exclusive_borrow {
                Some(loan) => loan.join_field(field),
                loan @ None => *loan = Some(Loan { field, ..Loan::whole(at, scope_depth) }),
            }
        }
    }

    /// Every moved owner and moved field: `(binding, name or name.field)`
    /// with the span of the move.
    fn moved_places(&self) -> BTreeMap<(BindingId, String), Span> {
        let mut places = BTreeMap::new();
        for scope in &self.scopes {
            for (name, var) in scope {
                if let Some(at) = var.moved_at {
                    places.insert((var.binding, name.clone()), at);
                }
                for (field, at) in &var.moved_fields {
                    let separator = if field.starts_with('[') { "" } else { "." };
                    places.insert((var.binding, format!("{name}{separator}{field}")), *at);
                }
            }
        }
        places
    }

    /// Clear the moved state — called when a variable is re-assigned a new value.
    fn reinit(&mut self, name: &str) {
        for scope in self.scopes.iter_mut().rev() {
            if let Some(v) = scope.get_mut(name) {
                v.moved_at = None;
                v.moved_fields.clear();
                return;
            }
        }
    }

    /// Conservative branch merge: if a variable was moved in `branch`, mark it
    /// moved in `self` too (union of moved sets).
    /// Clear the moved state of owners (and moved fields) that every one of
    /// `branches` (the continuing paths of a complete `if`) reinitialized.
    fn reinit_where_all(&mut self, branches: &[&MoveEnv]) {
        if branches.is_empty() {
            return;
        }
        let find = |branch: &MoveEnv, binding: BindingId| {
            branch
                .scopes
                .iter()
                .flat_map(|scope| scope.values())
                .find(|var| var.binding == binding)
                .map(|var| (var.moved_at.is_some(), var.moved_fields.clone()))
        };
        for scope in &mut self.scopes {
            for var in scope.values_mut() {
                if var.moved_at.is_none() && var.moved_fields.is_empty() {
                    continue;
                }
                let states: Vec<_> = branches.iter().map(|branch| find(branch, var.binding)).collect();
                if states.iter().any(Option::is_none) {
                    continue;
                }
                if var.moved_at.is_some() && states.iter().all(|state| matches!(state, Some((false, _)))) {
                    var.moved_at = None;
                }
                var.moved_fields.retain(|(field, _)| {
                    states.iter().any(|state| {
                        state.as_ref().is_some_and(|(whole, fields)| *whole || fields.iter().any(|(moved, _)| moved == field))
                    })
                });
            }
        }
    }

    /// With an `else`, every continuing path ran one of `branches`: what each
    /// of them stopped borrowing is no longer borrowed after the join (a
    /// reference rebound on every path, plan C20bh). `apply_branch_moves`
    /// already added what the branches borrow.
    fn release_where_all(&mut self, branches: &[&MoveEnv]) {
        if branches.is_empty() {
            return;
        }
        let find = |branch: &MoveEnv, binding: BindingId| {
            branch
                .scopes
                .iter()
                .flat_map(|scope| scope.values())
                .find(|var| var.binding == binding)
                .map(|var| (var.view_origins.clone(), var.shared_borrow.is_some(), var.exclusive_borrow.is_some()))
        };
        for scope in &mut self.scopes {
            for var in scope.values_mut() {
                let Some(states) = branches
                    .iter()
                    .map(|branch| find(branch, var.binding))
                    .collect::<Option<Vec<_>>>()
                else {
                    continue;
                };
                var.view_origins
                    .retain(|origin| states.iter().any(|(origins, _, _)| origins.contains(origin)));
                if states.iter().all(|(_, shared, _)| !shared) {
                    var.shared_borrow = None;
                }
                if states.iter().all(|(_, _, exclusive)| !exclusive) {
                    var.exclusive_borrow = None;
                }
            }
        }
        self.prune_loan_holders();
    }

    /// Take the moved state of every owner from `other` (the same function
    /// at a deeper or equal scope).
    fn adopt_back_edge(&mut self, other: &MoveEnv) {
        let outer = self.scopes.len();
        for (depth, scope) in self.scopes.iter_mut().enumerate() {
            for var in scope.values_mut() {
                if let Some(source) = other
                    .scopes
                    .get(depth)
                    .and_then(|s| s.values().find(|source| source.binding == var.binding))
                {
                    var.moved_at = source.moved_at;
                    var.moved_fields = source.moved_fields.clone();
                    var.view_origins = source.view_origins.clone();
                    var.field_origins = source.field_origins.clone();
                    var.views_targets = source.views_targets.clone();
                    var.shared_borrow = source.shared_borrow.filter(|loan| loan.scope_depth < outer);
                    var.exclusive_borrow = source.exclusive_borrow.filter(|loan| loan.scope_depth < outer);
                    var.pending_storage = source.pending_storage.filter(|loan| loan.scope_depth < outer);
                }
            }
        }
        let live = self.loan_snapshot();
        let bindings: BTreeSet<BindingId> = self
            .scopes
            .iter()
            .flat_map(|scope| scope.values().map(|var| var.binding))
            .collect();
        self.loan_holders.clear();
        for (key, holders) in &other.loan_holders {
            if !live.contains_key(key) {
                continue;
            }
            let filtered: BTreeSet<(BindingId, String)> = holders
                .iter()
                .filter(|(holder, _)| bindings.contains(holder) || holder.is_loop_iterable())
                .cloned()
                .collect();
            if !filtered.is_empty() {
                self.loan_holders.insert(*key, filtered);
            }
        }
    }

    fn apply_moves_only(&mut self, branch: &MoveEnv) {
        let outer = self.scopes.len();
        for (depth, scope) in branch.scopes.iter().enumerate().take(outer) {
            for (name, var) in scope {
                let root = OwnerRoot {
                    binding: var.binding,
                    name: name.clone(),
                    scope_depth: depth,
                    field: None,
                };
                let Some(current) = self.root_mut(&root) else {
                    continue;
                };
                if let Some(at) = var.moved_at {
                    current.moved_at = Some(at);
                }
                for (field, at) in &var.moved_fields {
                    if !current.moved_fields.iter().any(|(moved, _)| moved == field) {
                        current.moved_fields.push((field.clone(), *at));
                    }
                }
            }
        }
    }

    fn loan_depth_snapshot(&self) -> BTreeMap<(BindingId, bool), (String, Span, Option<u64>, usize)> {
        let mut loans = BTreeMap::new();
        for scope in &self.scopes {
            for (name, var) in scope {
                if let Some(loan) = var.shared_borrow {
                    loans.insert((var.binding, false), (name.clone(), loan.at, loan.field, loan.scope_depth));
                }
                if let Some(loan) = var.exclusive_borrow {
                    loans.insert((var.binding, true), (name.clone(), loan.at, loan.field, loan.scope_depth));
                }
            }
        }
        loans
    }

    /// Owners declared outside the innermost loop that are moved now, whole
    /// (`t`) or by a field (`p.a`).
    fn moved_loop_outer_owners(&self) -> Vec<(BindingId, String, Span)> {
        self.scopes
            .iter()
            .flat_map(|scope| scope.iter())
            .filter(|(_, var)| var.loop_depth_at_decl < self.loop_depth)
            .flat_map(|(name, var)| {
                var.moved_at
                    .map(|at| (var.binding, name.clone(), at))
                    .into_iter()
                    .chain(var.moved_fields.iter().map(move |(path, at)| {
                        let separator = if path.starts_with('[') { "" } else { "." };
                        (var.binding, format!("{name}{separator}{path}"), *at)
                    }))
            })
            .collect()
    }

    /// Mark `name` (or its field, `name.path`) moved at `at` on the path
    /// that leaves a loop.
    fn mark_moved_binding(&mut self, binding: BindingId, name: &str, at: Span) {
        // `p.a` names a field, `a[0]` (no separator) an element (plan
        // C20dh: the element move before a `break` was dropped).
        let split = name.find(['.', '[']);
        let (root, field) = match split {
            Some(at) if name.as_bytes()[at] == b'.' => (&name[..at], Some(&name[at + 1..])),
            Some(at) => (&name[..at], Some(&name[at..])),
            None => (name, None),
        };
        for scope in &mut self.scopes {
            if let Some(var) = scope.get_mut(root)
                && var.binding == binding
            {
                match field {
                    None if var.moved_at.is_none() => var.moved_at = Some(at),
                    Some(field) if !var.moved_fields.iter().any(|(moved, _)| moved == field) => {
                        var.moved_fields.push((field.to_string(), at));
                    }
                    _ => {}
                }
            }
        }
    }

    /// Join what the outer bindings borrow on a path leaving a loop
    /// (`break`) into `self`, the state after the loop: their view origins,
    /// and the loans that outlive the loop body (taken for an outer holder),
    /// with their holders. Loans of the body's own scopes ended with it.
    fn join_exit_borrows(&mut self, state: &MoveEnv) {
        let outer = self.scopes.len();
        for (depth, scope) in state.scopes.iter().enumerate().take(outer) {
            for (name, var) in scope {
                let root = OwnerRoot { binding: var.binding, name: name.clone(), scope_depth: depth, field: None };
                let Some(current) = self.root_mut(&root) else {
                    continue;
                };
                current.join_view_origins(var);
                for (current_loan, exit_loan) in
                    [(&mut current.shared_borrow, var.shared_borrow), (&mut current.exclusive_borrow, var.exclusive_borrow)]
                {
                    let Some(loan) = exit_loan.filter(|loan| loan.scope_depth < outer) else {
                        continue;
                    };
                    match current_loan {
                        Some(existing) => {
                            existing.scope_depth = existing.scope_depth.min(loan.scope_depth);
                            existing.join_field(loan.field);
                        }
                        None => *current_loan = Some(loan),
                    }
                }
            }
        }
        let live = self.loan_snapshot();
        let bindings: BTreeSet<BindingId> =
            self.scopes.iter().flat_map(|scope| scope.values().map(|var| var.binding)).collect();
        for (key, holders) in &state.loan_holders {
            if !live.contains_key(key) {
                continue;
            }
            let entry = self.loan_holders.entry(*key).or_default();
            entry.extend(
                holders.iter().filter(|(holder, _)| bindings.contains(holder) || holder.is_loop_iterable()).cloned(),
            );
        }
    }

    fn apply_branch_moves(&mut self, branch: &MoveEnv) {
        for (depth, scope) in branch.scopes.iter().enumerate() {
            for (name, var) in scope {
                let root = OwnerRoot {
                    binding: var.binding,
                    name: name.clone(),
                    scope_depth: depth,
                    field: None,
                };
                let Some(current) = self.root_mut(&root) else {
                    continue;
                };
                if let Some(at) = var.moved_at {
                    current.moved_at = Some(at);
                }
                // A field moved on any path is unavailable after the join.
                for (field, at) in &var.moved_fields {
                    if !current.moved_fields.iter().any(|(moved, _)| moved == field) {
                        current.moved_fields.push((field.clone(), *at));
                    }
                }
                for (current_loan, branch_loan) in [
                    (&mut current.shared_borrow, var.shared_borrow),
                    (&mut current.exclusive_borrow, var.exclusive_borrow),
                    (&mut current.pending_storage, var.pending_storage),
                ] {
                    if let Some(loan) = branch_loan {
                        match current_loan {
                            Some(existing) if existing.scope_depth <= loan.scope_depth => {
                                existing.join_field(loan.field);
                            }
                            Some(existing) => {
                                let field = existing.field;
                                *existing = loan;
                                existing.join_field(field);
                            }
                            None => *current_loan = Some(loan),
                        }
                    }
                }
                current.join_view_origins(var);
            }
        }
    }
}

fn assignment_target_ident(expr: &Expr) -> Option<&str> {
    match &expr.node {
        ExprKind::Ident(name) => Some(name),
        ExprKind::Group(inner) => assignment_target_ident(inner),
        _ => None,
    }
}

/// The place of an explicit borrow receiver (`(&w!)` in `(&w!).f()`, `&w`
/// in `(&w).f()`), else the receiver itself.
fn explicit_borrow_receiver(object: &Box<Expr>) -> &Box<Expr> {
    match &object.node {
        ExprKind::Group(inner) => {
            let place = explicit_borrow_receiver(inner);
            if std::ptr::eq(place, inner) { object } else { place }
        }
        ExprKind::Unary {
            op: UnaryOpKind::Ref | UnaryOpKind::RefMut,
            expr: inner,
        } if assignment_root_ident(inner).is_some() => inner,
        _ => object,
    }
}

/// Whether evaluating `expr` may run a call or an assignment.
fn evaluates_a_call(expr: &Expr) -> bool {
    struct Effects(bool);
    impl crate::parser::visit::MutVisitor for Effects {
        fn visit_expr(&mut self, expr: &mut Expr) {
            match &expr.node {
                ExprKind::Call { .. }
                | ExprKind::MethodCall { .. }
                | ExprKind::Assign { .. }
                | ExprKind::CompoundAssign { .. }
                | ExprKind::IncDec { .. } => self.0 = true,
                _ => crate::parser::visit::walk_expr(self, expr),
            }
        }
    }
    let mut effects = Effects(false);
    crate::parser::visit::MutVisitor::visit_expr(&mut effects, &mut expr.clone());
    effects.0
}

/// The target of each assignment written in `expr`.
fn assignments_within(expr: &Expr) -> Vec<Expr> {
    struct Assignments(Vec<Expr>);
    impl crate::parser::visit::MutVisitor for Assignments {
        fn visit_expr(&mut self, expr: &mut Expr) {
            if let ExprKind::Assign { target, .. } = &expr.node {
                self.0.push((**target).clone());
            }
            for mut value in crate::parser::format::placeholder_values(expr) {
                self.visit_expr(&mut value);
            }
            crate::parser::visit::walk_expr(self, expr);
        }
    }
    let mut assignments = Assignments(Vec::new());
    crate::parser::visit::MutVisitor::visit_expr(&mut assignments, &mut expr.clone());
    assignments.0
}

/// Turn the names that are live after `expr` into those live before it: what
/// `expr` always assigns is not, unless `expr` may read it as well.
fn live_before(expr: &Expr, live: &mut BTreeSet<String>) {
    fn overwritten(expr: &Expr, names: &mut Vec<String>) {
        match &expr.node {
            ExprKind::Assign { target, value } => {
                overwritten(value, names);
                match &strip_groups(target).node {
                    ExprKind::Ident(name) => names.push(name.clone()),
                    _ => overwritten(target, names),
                }
            }
            // What may not run overwrites nothing for certain.
            ExprKind::Binary { left, op: BinOpKind::AndAnd | BinOpKind::OrOr, .. } => overwritten(left, names),
            ExprKind::Match { scrutinee, .. } => overwritten(scrutinee, names),
            ExprKind::Closure { .. } => {}
            _ => crate::parser::captures::children(expr).into_iter().for_each(|child| overwritten(child, names)),
        }
    }
    let (mut read, mut assigned) = (Vec::new(), Vec::new());
    super::typecheck::collect_expr_identifiers(expr, &mut read);
    overwritten(expr, &mut assigned);
    for name in assigned {
        // One mention is the assignment; any other one may read the variable.
        if let Some(mention) = read.iter().position(|mentioned| *mentioned == name) {
            read.swap_remove(mention);
        }
        live.remove(&name);
    }
    live.extend(read);
}

/// Whether `expr` may contain an assignment.
fn may_assign(expr: &Expr) -> bool {
    match &expr.node {
        ExprKind::Assign { .. } => true,
        ExprKind::Literal(Literal::String(text)) => text.contains('{') && text.contains('='),
        _ => crate::parser::captures::children(expr).into_iter().any(may_assign),
    }
}

/// The variable whose value the assignment to `target` changes.
fn assigned_variable(target: &Expr) -> Option<&str> {
    match &target.node {
        ExprKind::Ident(name) => Some(name),
        ExprKind::Group(inner)
        | ExprKind::Cast { expr: inner, .. }
        | ExprKind::Unary { op: UnaryOpKind::Deref, expr: inner }
        | ExprKind::Field { object: inner, .. }
        | ExprKind::Index { object: inner, .. } => assigned_variable(inner),
        _ => None,
    }
}

/// The expressions of `stmt` itself, not those of its blocks.
fn stmt_expressions(stmt: &Stmt) -> Vec<&Expr> {
    match &stmt.node {
        StmtKind::Var { value: Some(value), .. }
        | StmtKind::Const { value, .. }
        | StmtKind::Return(Some(value))
        | StmtKind::ExprStmt(value) => vec![value],
        // The later conditions run in the state that the first one left.
        StmtKind::If { condition, .. } => vec![condition],
        StmtKind::For { kind, .. } => match kind {
            ForLoop::Each { iter: ForIter::Iter(iterable), .. } => vec![iterable],
            ForLoop::Each { iter: ForIter::Range { start, end, .. }, .. } => vec![start, end],
            // These run again in every pass (`bc_loop_header_expr`).
            ForLoop::CStyle { .. } | ForLoop::Cond { .. } => Vec::new(),
        },
        _ => Vec::new(),
    }
}

/// The way from its variable to a place: the field names, `[k]` for a literal
/// index and `[*]` for any other. References on the way are not named.
fn place_steps(place: &Expr) -> Vec<String> {
    let (holder, step) = match &place.node {
        ExprKind::Group(inner)
        | ExprKind::Cast { expr: inner, .. }
        | ExprKind::Unary { op: UnaryOpKind::Deref, expr: inner } => return place_steps(inner),
        ExprKind::Field { object, name } => (object, name.clone()),
        ExprKind::Index { object, indices } => {
            let index = match indices.as_slice() {
                [index] => match &strip_groups(index).node {
                    ExprKind::Literal(Literal::Int(index)) => format!("[{index}]"),
                    _ => "[*]".to_string(),
                },
                _ => "[*]".to_string(),
            };
            (object, index)
        }
        _ => return Vec::new(),
    };
    let mut steps = place_steps(holder);
    steps.push(step);
    steps
}

/// The index operands of a place, in the order they run.
fn place_indices(place: &Expr) -> Vec<&Expr> {
    match &place.node {
        ExprKind::Group(inner)
        | ExprKind::Cast { expr: inner, .. }
        | ExprKind::Unary { op: UnaryOpKind::Deref, expr: inner }
        | ExprKind::Field { object: inner, .. } => place_indices(inner),
        ExprKind::Index { object, indices } => {
            let mut operands = place_indices(object);
            operands.extend(indices);
            operands
        }
        _ => Vec::new(),
    }
}

/// Whether the place at `outer` may be the one at `inner` or hold it.
fn may_hold_place(outer: &[String], inner: &[String]) -> bool {
    let unknown = |step: &String| step == "[*]";
    outer.len() <= inner.len()
        && outer.iter().zip(inner).all(|(left, right)| {
            left == right || (left.starts_with('[') && right.starts_with('[') && (unknown(left) || unknown(right)))
        })
}

fn projection_root_ident(expr: &Expr) -> Option<&str> {
    match &expr.node {
        ExprKind::Ident(name) => Some(name),
        ExprKind::Group(inner)
        | ExprKind::Unary { expr: inner, .. }
        | ExprKind::Cast { expr: inner, .. }
        | ExprKind::Try { expr: inner } => projection_root_ident(inner),
        ExprKind::Field { object, .. } | ExprKind::Index { object, .. } => {
            projection_root_ident(object)
        }
        _ => None,
    }
}

/// A variable or a field/index projection of one (not a temporary value).
fn is_place_expr(expr: &Expr) -> bool {
    matches!(
        strip_groups(expr).node,
        ExprKind::Ident(_) | ExprKind::Field { .. } | ExprKind::Index { .. }
    )
}

/// Integers, floats and `bool`: values that can never hold an address.
fn is_primitive_scalar(ty: &TypeKind) -> bool {
    matches!(
        ty,
        TypeKind::Bool
            | TypeKind::Int8
            | TypeKind::Int16
            | TypeKind::Int32
            | TypeKind::Int64
            | TypeKind::Uint8
            | TypeKind::Uint16
            | TypeKind::Uint32
            | TypeKind::Uint64
            | TypeKind::Isize
            | TypeKind::Usize
            | TypeKind::Float16
            | TypeKind::Float32
            | TypeKind::Float64
    )
}

/// The field of `root` a projection starts with (`r` in `w.r.x`).
fn first_field_of<'e>(expr: &'e Expr, root: &str) -> Option<&'e str> {
    let mut place = strip_groups(expr);
    loop {
        match &place.node {
            ExprKind::Field { object, name } => {
                if matches!(&strip_groups(object).node, ExprKind::Ident(base) if base == root) {
                    return Some(name);
                }
                place = strip_groups(object);
            }
            ExprKind::Index { object, .. } => place = strip_groups(object),
            _ => return None,
        }
    }
}

/// Replaces reads of `root.<other field>` by a literal, so only uses of
/// `root` that can reach its `keep` field remain.
struct MaskOtherFields<'a> {
    root: &'a str,
    keep: &'a str,
}

impl crate::parser::visit::MutVisitor for MaskOtherFields<'_> {
    fn visit_expr(&mut self, expr: &mut Expr) {
        if let ExprKind::Field { object, name } = &expr.node
            && matches!(&strip_groups(object).node, ExprKind::Ident(base) if base == self.root)
            && name != self.keep
        {
            expr.node = ExprKind::Literal(Literal::Int(0));
            return;
        }
        crate::parser::visit::walk_expr(self, expr);
    }
}

fn strip_groups(expr: &Expr) -> &Expr {
    match &expr.node {
        ExprKind::Group(inner) => strip_groups(inner),
        _ => expr,
    }
}

/// The expression a field/index projection chain starts from (`t` for
/// `(t.a)[0].r`), without looking through dereferences.
fn projection_base(expr: &Expr) -> &Expr {
    match &expr.node {
        ExprKind::Group(inner) => projection_base(inner),
        ExprKind::Field { object, .. } | ExprKind::Index { object, .. } => projection_base(object),
        _ => expr,
    }
}

/// `expr` without groups and casts: a cast to its own type is still the
/// place (`match (v as V)`).
fn strip_casts(mut expr: &Expr) -> &Expr {
    while let ExprKind::Group(inner) | ExprKind::Cast { expr: inner, .. } = &expr.node {
        expr = inner;
    }
    expr
}

/// Where the value of an expression may live (`bc_yielded_storage`).
/// An argument whose reference a call result may hold.
struct LentArgument<'e> {
    argument: &'e Expr,
    exclusive: bool,
    /// The method call or user `index` that borrows `argument` implicitly.
    receiver_of: Option<&'e Expr>,
}

#[derive(Clone, Default)]
struct YieldedStorage<'e> {
    /// The variables whose own storage it may be.
    roots: Vec<&'e str>,
    /// The variables that calls it is read out of took references from.
    lenders: Vec<&'e str>,
    /// Whether it may be a value ending with the full expression.
    temporary: bool,
}

/// `o.i.s` as the root `o` and the dotted field path `i.s`; `None` for a
/// place reached through an index, dereference or call.
/// An element at an integer literal index is the segment `[k]` (`a[0].s`
/// is `[0].s`).
fn field_path(expr: &Expr) -> Option<(&str, String)> {
    let (object, segment) = match &expr.node {
        ExprKind::Group(inner) => return field_path(inner),
        ExprKind::Field { object, name } => (object, name.clone()),
        ExprKind::Index { object, indices } => match indices.as_slice() {
            [index] => match strip_groups(index).node {
                ExprKind::Literal(Literal::Int(k)) => (object, format!("[{k}]")),
                _ => return None,
            },
            _ => return None,
        },
        _ => return None,
    };
    match &strip_groups(object).node {
        ExprKind::Ident(root) => Some((root.as_str(), segment)),
        _ => {
            let (root, path) = field_path(object)?;
            Some((root, format!("{path}.{segment}")))
        }
    }
}

/// Whether field path `a` lies within `b` (`i.s` within `i`), or is `b`.
fn field_path_within(a: &str, b: &str) -> bool {
    a == b || a.strip_prefix(b).is_some_and(|rest| rest.starts_with('.'))
}

/// What the part of a struct local at `path` holds, from an exact
/// attribution (`OwnedVar::field_origins`): the entries for `path`, for
/// the fields nested in it and for an enclosing field attributed whole.
fn field_origins_at(map: &BTreeMap<String, BTreeSet<ViewOrigin>>, path: &str) -> BTreeSet<ViewOrigin> {
    map.iter()
        .filter(|(key, _)| field_path_within(key, path) || field_path_within(path, key))
        .flat_map(|(_, origins)| origins.iter().cloned())
        .collect()
}

/// `o.<path> = value` with the parts of the new value attributed by
/// `parts` (relative paths, `""` for the whole value): what the field held
/// is replaced, unless an enclosing field is attributed whole, which then
/// also holds the new value.
fn field_origins_store(
    map: &mut BTreeMap<String, BTreeSet<ViewOrigin>>,
    path: &str,
    parts: BTreeMap<String, BTreeSet<ViewOrigin>>,
) {
    if let Some(enclosing) = map.keys().find(|key| *key != path && field_path_within(path, key)).cloned() {
        let entry = map.entry(enclosing).or_default();
        entry.extend(parts.into_values().flatten());
        return;
    }
    map.retain(|key, _| !field_path_within(key, path));
    for (relative, origins) in parts {
        let key = if relative.is_empty() { path.to_string() } else { format!("{path}.{relative}") };
        map.insert(key, origins);
    }
}

/// Borrow summaries of a QZI callee derived from its verified ownership
/// certificate (D-037 item 5): the record is recomputed from the bytecode on
/// load, so these sets are machine-checked and compose transitively through
/// the callee's own calls. Indexed by declared parameter slot.
#[derive(Debug, Clone, Default)]
struct CertifiedBorrows {
    /// Slots whose borrows the result may hold (`returned` or `stored`).
    retained: BTreeSet<usize>,
    /// `(target, source)`: a source slot's borrows may be stored through the
    /// target reference slot (`writes_through` x `stored`).
    stores: BTreeSet<(usize, usize)>,
    /// Retained or stored slots that carry exclusive references.
    captured: BTreeSet<usize>,
}

// ── Borrow-check pass ─────────────────────────────────────────────────────────

impl Analyzer {
    /// Check every body until the parameter view-store summaries
    /// (`param_view_stores`) stop changing; only the last round's errors are
    /// kept. Summaries only grow, so this terminates.
    pub(super) fn run_borrow_check_pass(&mut self, program: &Program) {
        loop {
            let before = (
                self.param_view_stores.clone(),
                self.param_exclusive_captures.clone(),
                self.param_thread_crossings.clone(),
            );
            let errors = self.errors.len();
            self.run_borrow_check_round(program);
            if (&self.param_view_stores, &self.param_exclusive_captures, &self.param_thread_crossings)
                == (&before.0, &before.1, &before.2)
            {
                break;
            }
            self.errors.truncate(errors);
        }
        self.bc_reject_crossing_function_values();
        self.bc_reject_crossing_trait_impls();
    }

    fn run_borrow_check_round(&mut self, program: &Program) {
        for (item, impl_type) in borrow_checked_bodies(program) {
            let callable = self.bc_body_callable(item, impl_type.as_deref());
            let generic_params = self.generic_params_for_function(&callable);
            self.bc_check_body(callable, generic_params, item, impl_type.is_some());
        }
    }

    /// The callable name the borrow pass checks `item` under: a function's
    /// module-qualified name, or `Type.method` for an impl method.
    fn bc_body_callable(&self, item: &Item, impl_type: Option<&str>) -> String {
        let ItemKind::Fn { name, .. } = &item.node else {
            unreachable!("borrow_checked_bodies yields functions");
        };
        match impl_type {
            Some(type_name) => format!("{type_name}.{name}"),
            None => self
                .module_path_for_span(item.span)
                .map(|module| format!("{module}.{name}"))
                .unwrap_or_else(|| name.clone()),
        }
    }

    /// Borrow-checks one function or method body under `generic_params`
    /// (the template's own, or none while a specialization's concrete types
    /// are substituted, see `validate_borrow_specializations`).
    fn bc_check_body(&mut self, callable: String, generic_params: Vec<String>, item: &Item, method: bool) {
        let ItemKind::Fn { name, params, body: Some(body), .. } = &item.node else {
            return;
        };
        self.current_function.push(callable);
        self.current_generic_params.push(generic_params);
        let mut env = if method {
            let has_consuming_receiver = params.first().is_some_and(|param| {
                param.name == "self"
                    && !matches!(
                        self.resolve_type_aliases(&self.bc_specialized(param.ty.node.clone())),
                        TypeKind::Ref { .. } | TypeKind::MutRef { .. }
                    )
            });
            let is_consuming_destructor = has_consuming_receiver && name.rsplit('.').next() == Some("free");
            if is_consuming_destructor {
                MoveEnv::for_consuming_destructor("self".to_string())
            } else if has_consuming_receiver {
                MoveEnv::for_consuming_receiver("self".to_string())
            } else {
                MoveEnv::new()
            }
        } else {
            MoveEnv::new()
        };
        for (slot, p) in params.iter().enumerate() {
            self.bc_declare_parameter(p, slot, &mut env);
        }
        self.bc_block(body, &mut env);
        self.current_generic_params.pop();
        let _ = self.current_function.pop();
    }

    /// Rechecks the body of every generic function or method for each of its
    /// concrete specializations whose type arguments may hold borrowed views
    /// (plan C20bx). A template checks a parameter `T` as a value that
    /// borrows nothing; instantiated as `str`, `&String` or a holder of
    /// them, `ret f(&s)` returns a view of a dead local. The recheck runs the
    /// same analysis with the concrete types substituted. It reports only
    /// diagnostics, keyed by source span (the first specialization that
    /// fails names itself); summaries the template run recorded are kept.
    pub(super) fn validate_borrow_specializations(
        &mut self,
        program: &Program,
        concrete: &BTreeSet<OwnershipCallableId>,
        checkpoint: &mut impl FnMut() -> Result<(), crate::cancel::Cancelled>,
    ) -> Result<(), crate::cancel::Cancelled> {
        let mut bodies: HashMap<String, (&Item, bool)> = HashMap::new();
        for (item, impl_type) in borrow_checked_bodies(program) {
            // The prelude's containers move elements in and out of raw
            // storage through intrinsics that carry no borrow facts; their
            // templates are trusted and summarized for callers.
            if self.is_prelude_span(item.span) {
                continue;
            }
            bodies.insert(self.bc_body_callable(item, impl_type.as_deref()), (item, impl_type.is_some()));
        }
        let impl_targets = impl_method_targets(program);
        let mut seen = BTreeSet::new();
        let mut reported: HashSet<(usize, usize)> = self.errors.iter().map(|error| (error.span.start, error.span.end)).collect();
        let mut diagnostics = Vec::new();
        let monomorphizations = self.monomorphizations.clone();
        for mono in &monomorphizations {
            checkpoint()?;
            let Some(&(item, method)) = bodies.get(&mono.fn_name) else {
                continue;
            };
            let identity = self.ownership_callable_id(&mono.fn_name, &mono.type_args);
                if !concrete.contains(&identity) || !seen.insert(identity) {
                continue;
            }
            if !mono.type_args.iter().any(|ty| self.bc_may_hold_borrowed_views(&self.resolve_type_aliases(ty))) {
                continue;
            }
            let Some(substitution) = self.bc_specialization_substitution(mono, impl_targets.get(&mono.fn_name)) else {
                // Every specialization holding views must be checked: one
                // whose parameters cannot be matched is a compiler defect.
                diagnostics.push(SemanticError {
                    span: item.span,
                    code: "S10",
                    message: format!(
                        "internal: cannot borrow-check specialization `{}` (its type arguments do not match the declaration's parameters)",
                        mono.mangled_name
                    ),
                });
                continue;
            };
            let errors = self.errors.len();
            let saved = (
                self.param_view_stores.clone(),
                self.param_exclusive_captures.clone(),
                self.param_thread_crossings.clone(),
                self.pending_contiguous_value_reads.len(),
                self.monomorphizations.len(),
            );
            self.borrow_specialization = substitution;
            self.bc_check_body(mono.fn_name.clone(), Vec::new(), item, method);
            self.borrow_specialization.clear();
            let found = self.errors.split_off(errors);
            self.param_view_stores = saved.0;
            self.param_exclusive_captures = saved.1;
            self.param_thread_crossings = saved.2;
            self.pending_contiguous_value_reads.truncate(saved.3);
            self.monomorphizations.truncate(saved.4);
            for error in found {
                if error.code == "S10" && reported.insert((error.span.start, error.span.end)) {
                    diagnostics.push(SemanticError {
                        span: error.span,
                        code: error.code,
                        message: format!("specialization `{}`: {}", mono.mangled_name, error.message),
                    });
                }
            }
        }
        self.errors.extend(diagnostics);
        Ok(())
    }

    /// The template parameters of `mono`'s declaration bound to its concrete
    /// type arguments. A method's arguments are the struct's (in declaration
    /// order) followed by the method's own; an impl may pin some of the
    /// struct's (`impl P[A, i32]`, plan C20df), so they are matched against
    /// its target type.
    pub(super) fn bc_specialization_substitution(
        &self,
        mono: &MonomorphizationInfo,
        impl_target: Option<&TypeKind>,
    ) -> Option<HashMap<String, TypeKind>> {
        let arguments: Vec<TypeKind> = mono.type_args.iter().map(|ty| self.resolve_type_aliases(ty)).collect();
        let parameters = self.generic_params_for_function(&mono.fn_name);
        let own_count = self.resolve_symbol(&mono.fn_name).map_or(0, |symbol| symbol.generic_params.len());
        if parameters.len() == arguments.len() && impl_target.is_none_or(|target| match target {
            // A call without a receiver (`P.mk(x)` of `impl P[B, i64]`)
            // carries the impl's parameters, not the struct's arguments.
            TypeKind::Named { type_args, .. } => type_args.len() + own_count != arguments.len() || type_args.iter().all(|argument| {
                matches!(&argument.node, TypeKind::Named { name, type_args } if type_args.is_empty() && parameters.contains(name))
            }),
            _ => true,
        }) {
            return Some(parameters.into_iter().zip(arguments).collect());
        }
        let TypeKind::Named { name, type_args: target_args } = impl_target? else {
            return None;
        };
        let struct_parameters = self.struct_generic_params.get(name.as_str())?.len();
        if target_args.len() != struct_parameters || arguments.len() < struct_parameters {
            return None;
        }
        let impl_parameters = self.impl_generic_params.get(&mono.fn_name).cloned().unwrap_or_default();
        let own: Vec<String> = self.resolve_symbol(&mono.fn_name).map(|symbol| symbol.generic_params.clone()).unwrap_or_default();
        if arguments.len() != struct_parameters + own.len() {
            return None;
        }
        let mut substitution = HashMap::new();
        for (pattern, concrete) in target_args.iter().zip(&arguments[..struct_parameters]) {
            super::typecheck::infer_type_subst(&pattern.node, concrete, &impl_parameters, &mut substitution);
        }
        if impl_parameters.iter().any(|parameter| !substitution.contains_key(parameter)) {
            return None;
        }
        substitution.extend(own.into_iter().zip(arguments[struct_parameters..].iter().cloned()));
        Some(substitution)
    }

    /// The impl target of `mono`'s method when it does not cover the type
    /// arguments the specialization was requested for: `x.sz()` of `x: Q[T]`
    /// finds `impl Sz for Q[String]` in the generic body, and the instance
    /// for `T = i64` would read an integer as a `String`.
    pub(super) fn uncovered_impl_target(&self, mono: &MonomorphizationInfo) -> Option<TypeKind> {
        let target = self.method_impl_targets.get(&mono.fn_name)?;
        let TypeKind::Named { name, type_args } = target else {
            return None;
        };
        let own = self.resolve_symbol(&mono.fn_name).map_or(0, |symbol| symbol.generic_params.len());
        if type_args.is_empty() || mono.type_args.len() != type_args.len() + own {
            return None;
        }
        let parameters = self.impl_generic_params.get(&mono.fn_name).cloned().unwrap_or_default();
        let arguments = &mono.type_args[..type_args.len()];
        let mut substitution = HashMap::new();
        for (pattern, concrete) in type_args.iter().zip(arguments) {
            super::typecheck::infer_type_subst(&pattern.node, concrete, &parameters, &mut substitution);
        }
        let covered = type_args.iter().zip(arguments).all(|(pattern, concrete)| {
            let pattern = self.resolve_type_aliases(&substitute_type_kind(&pattern.node, &substitution));
            self.types_compatible(&pattern, &self.resolve_type_aliases(concrete))
        });
        (!covered).then(|| TypeKind::Named { name: name.clone(), type_args: type_args.clone() })
    }

    /// An owner declared outside a loop and moved inside it reaches the next
    /// iteration moved (at the end of the body or at a `continue`) unless the
    /// path reinitialized it. The body is checked again from that back-edge
    /// state until the set of moved owners stops growing: a use before the
    /// next reinitialization is an error, a reinitializing assignment
    /// (`t = make()`, `take((t = make()))`) is not. The paths leaving the loop
    /// in these passes join `exits`.
    #[allow(clippy::too_many_arguments)]
    fn bc_check_back_edge(
        &mut self,
        stmt: &Stmt,
        kind: &ForLoop,
        body: &Block,
        outer: &MoveEnv,
        loop_env: &MoveEnv,
        reachable: bool,
        exits: &mut LoopExits,
    ) {
        if !reachable {
            return;
        }
        let mut state = loop_env.clone();
        let mut checked: BTreeSet<(BindingId, String)> = BTreeSet::new();
        let mut reported = BTreeSet::new();
        let mut known: BTreeSet<(usize, usize, String)> = self
            .errors
            .iter()
            .map(|error| (error.span.start, error.span.end, error.message.clone()))
            .collect();
        loop {
            let moved: Vec<_> = state
                .moved_loop_outer_owners()
                .into_iter()
                .filter(|(binding, name, _)| !exits.entry_moved.contains(&(*binding, name.clone())))
                .collect();
            // A field's moved bit is consulted only by code after the move,
            // so a field must be owned again before the iteration ends.
            for (binding, name, at) in &moved {
                if (name.contains('.') || name.contains('[')) && reported.insert((*binding, name.clone())) {
                    let part = if name.contains('[') { "element" } else { "field" };
                    self.push_error(
                        *at,
                        "S10",
                        format!(
                            "cannot move '{name}' inside a loop: reinitialize the {part} before the iteration ends, or `break`"
                        ),
                    );
                }
            }
            let fresh: Vec<_> = moved
                .iter()
                .filter(|(binding, name, _)| !name.contains('.') && !checked.contains(&(*binding, name.clone())))
                .map(|(binding, name, _)| (*binding, name.clone()))
                .collect();
            if fresh.is_empty() {
                return;
            }
            checked.extend(fresh);
            let first_new = self.errors.len();
            self.bc_loop_exits.push(LoopExits { entry_moved: exits.entry_moved.clone(), ..Default::default() });
            let reachable = self.bc_loop_iteration(stmt, kind, body, outer, &mut state);
            let pass = self.bc_loop_exits.pop().unwrap_or_default();
            exits.breaks.extend(pass.breaks);
            exits.break_states.extend(pass.break_states);
            let found: Vec<_> = self.errors.drain(first_new..).collect();
            for mut error in found {
                let key = (error.span.start, error.span.end, error.message.clone());
                if error.message.contains("moved") && known.insert(key) {
                    error.message.push_str(
                        " inside a loop, in the previous iteration: reinitialize it before the next use, or `break`",
                    );
                    self.errors.push(error);
                }
            }
            if !reachable {
                return;
            }
        }
    }

    /// Record the loop's own exit test (its condition, or the end of the
    /// iterated values) as a path leaving the loop from `env`.
    fn bc_record_loop_exit(&mut self, env: &MoveEnv) {
        let moved = env.moved_loop_outer_owners();
        if let Some(exits) = self.bc_loop_exits.last_mut() {
            let moved = moved
                .into_iter()
                .filter(|(binding, name, _)| !exits.entry_moved.contains(&(*binding, name.clone())));
            exits.breaks.extend(moved);
        }
    }

    /// Join the `continue` states of the current pass with the end of `body`
    /// into `loop_env`, the state on the back edge. False when no path
    /// reaches the back edge.
    fn bc_join_back_edge(&mut self, body: &Block, loop_env: &mut MoveEnv) -> bool {
        let continues = self
            .bc_loop_exits
            .last_mut()
            .map(|exits| std::mem::take(&mut exits.continues))
            .unwrap_or_default();
        let mut states = continues.iter();
        if self.bc_block_leaves_branch(body, true) {
            // The end of the body is unreachable: the back edge carries only
            // what the `continue` paths moved and borrowed.
            let Some(first) = states.next() else {
                return false;
            };
            loop_env.adopt_back_edge(first);
        }
        for state in states {
            loop_env.apply_moves_only(state);
            loop_env.join_exit_borrows(state);
        }
        true
    }

    /// The release points of `stmt` (`ReleasePoints`), when it has any.
    fn bc_release_points(
        &self,
        stmt: &Stmt,
        later: &BTreeSet<String>,
        env: &MoveEnv,
        depth: usize,
    ) -> Option<ReleasePoints> {
        let value = match &stmt.node {
            StmtKind::Var { value: Some(value), .. }
            | StmtKind::Const { value, .. }
            | StmtKind::Return(Some(value))
            | StmtKind::ExprStmt(value) => value,
            _ => return None,
        };
        let mut points = HashMap::new();
        self.bc_collect_release_points(value, &BTreeSet::new(), &BTreeSet::new(), &mut points);
        if points.len() < 2 {
            return None;
        }
        // Only the current holders' names are looked up later.
        let later = env
            .loan_holders
            .values()
            .flatten()
            .map(|(_, name)| name)
            .filter(|name| later.contains(*name))
            .cloned()
            .collect();
        Some(ReleasePoints { depth, later, points })
    }

    /// Record `expr` as a release point with the names the statement may
    /// still use while it runs: `earlier`, the operands that ran before and
    /// whose values are still pending, `later`, the operands that run after
    /// it, and its own. Its operands are release points too when their
    /// evaluation order is known: both operands of an arithmetic or
    /// comparison operator, the positional arguments of a call, the value of
    /// an assignment. An operand that ran before is finished, and drops out
    /// of `earlier`, only when it is a simple scalar computation
    /// (`bc_finished_scalar_operand`): any other value stays pending until
    /// its parent runs (`f(r, take(p))`).
    fn bc_collect_release_points(
        &self,
        expr: &Expr,
        earlier: &BTreeSet<String>,
        later: &BTreeSet<String>,
        points: &mut HashMap<(usize, usize), ReleasePoint>,
    ) {
        use super::typecheck::collect_expr_identifiers;
        let names = |expr: &Expr, into: &mut BTreeSet<String>| {
            let mut found = Vec::new();
            collect_expr_identifiers(expr, &mut found);
            into.extend(found);
        };
        let mut live: BTreeSet<String> = earlier.union(later).cloned().collect();
        names(expr, &mut live);
        points.insert((expr.span.start, expr.span.end), ReleasePoint { pending: earlier.clone(), live });
        // (runs before the operands, operands in order, runs after them)
        let (before, operands, after): (Vec<&Expr>, Vec<&Expr>, Vec<&Expr>) = match &expr.node {
            ExprKind::Binary { left, op: BinOpKind::AndAnd | BinOpKind::OrOr, right } => {
                // The right operand runs on a branch path: only the left one
                // is a point.
                (Vec::new(), vec![left.as_ref()], vec![right.as_ref()])
            }
            ExprKind::Binary { left, right, .. } => (Vec::new(), vec![left.as_ref(), right.as_ref()], Vec::new()),
            ExprKind::Call { callee, args, named_args, .. } if named_args.is_empty() => {
                (vec![callee.as_ref()], args.iter().collect(), Vec::new())
            }
            ExprKind::Group(inner)
            | ExprKind::Cast { expr: inner, .. }
            | ExprKind::Unary { op: UnaryOpKind::Neg | UnaryOpKind::Not, expr: inner } => {
                (Vec::new(), vec![inner.as_ref()], Vec::new())
            }
            // The target place is written after the value runs; it counts as
            // pending throughout.
            ExprKind::Assign { target, value } | ExprKind::CompoundAssign { target, value, .. } => {
                (vec![target.as_ref()], vec![value.as_ref()], Vec::new())
            }
            _ => return,
        };
        for (position, operand) in operands.iter().enumerate() {
            let mut operand_earlier = earlier.clone();
            for other in &before {
                names(other, &mut operand_earlier);
            }
            let mut operand_later = later.clone();
            for other in &after {
                names(other, &mut operand_later);
            }
            for (index, other) in operands.iter().enumerate() {
                if index > position {
                    names(other, &mut operand_later);
                } else if index < position && !self.bc_finished_scalar_operand(other) {
                    names(other, &mut operand_earlier);
                }
            }
            self.bc_collect_release_points(operand, &operand_earlier, &operand_later, points);
        }
    }

    /// Whether `expr`, once evaluated, holds nothing borrowed and left no
    /// reference behind: a scalar computed from variables, fields, literals,
    /// operators and direct calls (which cannot store a reference, D-014)
    /// that take at most one non-scalar argument, so they cannot store one
    /// argument into another.
    fn bc_finished_scalar_operand(&self, expr: &Expr) -> bool {
        let scalar = |expr: &Expr| {
            self.bc_annotated_type(expr)
                .is_some_and(|ty| is_scalar_kind(&self.resolve_type_aliases(&ty)))
        };
        fn simple(analyzer: &Analyzer, expr: &Expr, scalar: &dyn Fn(&Expr) -> bool) -> bool {
            match &expr.node {
                ExprKind::Ident(_) | ExprKind::Literal(_) => true,
                ExprKind::Group(inner)
                | ExprKind::Cast { expr: inner, .. }
                | ExprKind::Field { object: inner, .. }
                | ExprKind::Unary { op: UnaryOpKind::Neg | UnaryOpKind::Not | UnaryOpKind::Deref, expr: inner } => {
                    simple(analyzer, inner, scalar)
                }
                ExprKind::Binary { left, right, .. } => {
                    simple(analyzer, left, scalar) && simple(analyzer, right, scalar)
                }
                ExprKind::Call { callee, args, named_args, .. } => {
                    matches!(callee.node, ExprKind::Ident(_))
                        && named_args.is_empty()
                        && analyzer.bc_resolved_direct_call(expr)
                        && args.iter().all(|arg| simple(analyzer, arg, scalar))
                        && args.iter().filter(|arg| !scalar(arg)).count() <= 1
                }
                _ => false,
            }
        }
        scalar(expr) && simple(self, expr, &scalar)
    }

    fn bc_block(&mut self, block: &Block, env: &mut MoveEnv) {
        env.enter_scope();
        self.bc_block_statements(block, env);
        env.exit_scope();
        env.prune_loan_holders();
    }

    /// Whether `stmt` can execute a `break` or `continue` targeting an
    /// enclosing loop (stopping at nested `for` loops, which bind their own).
    fn stmt_may_exit_loop(stmt: &Stmt) -> bool {
        match &stmt.node {
            StmtKind::Break | StmtKind::Continue => true,
            StmtKind::If {
                then_block,
                else_if,
                else_block,
                ..
            } => {
                then_block.stmts.iter().any(Self::stmt_may_exit_loop)
                    || else_if
                        .iter()
                        .any(|(_, block)| block.stmts.iter().any(Self::stmt_may_exit_loop))
                    || else_block
                        .as_ref()
                        .is_some_and(|block| block.stmts.iter().any(Self::stmt_may_exit_loop))
            }
            StmtKind::UnsafeBlock { body } | StmtKind::CfgBlock { body, .. } => {
                body.stmts.iter().any(Self::stmt_may_exit_loop)
            }
            StmtKind::For { .. } => false,
            _ => false,
        }
    }

    /// Backward liveness over `stmts` starting from `live_out`: a plain
    /// unconditional overwrite `v = expr` kills `v` before reading `expr`
    /// (plan C20dn), while any statement that can `break` or `continue` out
    /// of an enclosing loop (even nested inside `if`) conservatively restores
    /// `live_out`.
    fn bc_block_live_after(stmts: &[Stmt], live_out: &BTreeSet<String>) -> (BTreeSet<String>, Vec<BTreeSet<String>>) {
        // If `stmts` declares a shadowing local `var v` while an outer `v` is
        // live after the block, assigning to the inner `v` must not kill the
        // outer `v` in `live_out`.
        let declared_in_block: HashSet<&str> = stmts
            .iter()
            .filter_map(|stmt| match &stmt.node {
                StmtKind::Var { name, .. } | StmtKind::Const { name, .. } => Some(name.as_str()),
                _ => None,
            })
            .collect();
        let mut live = live_out.clone();
        let mut after = vec![BTreeSet::new(); stmts.len()];
        for (index, stmt) in stmts.iter().enumerate().rev() {
            after[index] = live.clone();
            match &stmt.node {
                StmtKind::ExprStmt(expr)
                    if matches!(
                        &strip_groups(expr).node,
                        ExprKind::Assign { target, .. } if matches!(strip_groups(target).node, ExprKind::Ident(_))
                    ) =>
                {
                    if let ExprKind::Assign { target, value } = &strip_groups(expr).node
                        && let ExprKind::Ident(name) = &strip_groups(target).node
                    {
                        if !(declared_in_block.contains(name.as_str()) && live_out.contains(name)) {
                            live.remove(name);
                        }
                        let mut used = Vec::new();
                        super::typecheck::collect_expr_identifiers(value, &mut used);
                        live.extend(used);
                    }
                }
                StmtKind::Var { name, value, .. } => {
                    if !live_out.contains(name) {
                        live.remove(name);
                    }
                    if let Some(value) = value {
                        let mut used = Vec::new();
                        super::typecheck::collect_expr_identifiers(value, &mut used);
                        live.extend(used);
                    }
                }
                StmtKind::Const { name, value, .. } => {
                    if !live_out.contains(name) {
                        live.remove(name);
                    }
                    let mut used = Vec::new();
                    super::typecheck::collect_expr_identifiers(value, &mut used);
                    live.extend(used);
                }
                _ => {
                    if Self::stmt_may_exit_loop(stmt) {
                        live.extend(live_out.iter().cloned());
                        // On its `break`/`continue` edge what is live after
                        // the loop (or at its head) is live after this
                        // statement too, though the code after it kills a
                        // name (`v = s.as_str(); if c { break; } v = "";`,
                        // fresh C18 re-audit 2026-12-22: use after free).
                        after[index].extend(live_out.iter().cloned());
                    }
                    let mut used = Vec::new();
                    collect_stmt_identifiers(stmt, &mut used);
                    live.extend(used);
                }
            }
        }
        (live, after)
    }

    fn bc_track_loan_holders(
        &self,
        stmt: &Stmt,
        local_later: &BTreeSet<String>,
        total_later: &BTreeSet<String>,
        before: &BTreeMap<(BindingId, bool), (String, Span, Option<u64>)>,
        depth: usize,
        env: &mut MoveEnv,
    ) {
        // A shared receiver cannot store arguments through itself.
        let receiver_may_store = |call: &Expr| {
            !self.bc_has_explicit_shared_receiver(call)
                && !matches!(&call.node, ExprKind::MethodCall { object, method, .. }
                    if self.bc_dynamic_receiver_is(object, method, false))
        };
        let closed_function_value = |ty: &TypeKind| {
            self.closed_function_value_targets(ty)
                .is_some_and(|targets| targets.closures.is_empty() && !targets.callees.is_empty())
        };
        let may_hold_borrows = |ty: &TypeKind| self.bc_may_hold_borrowed_views(ty);
        // A declared struct or enum, or a fixed array (after aliases).
        let is_aggregate = |ty: &TypeKind| match self.resolve_type_aliases(ty) {
            TypeKind::Named { name, .. } => self.struct_defs.contains_key(&name) || self.enums.contains_key(&name),
            TypeKind::Array { .. } => true,
            _ => false,
        };
        // A holder whose type cannot hold a reference variable's slot
        // (`bc_may_hold_reference_slot`): `const q = *pp` or `pick(&r)`
        // giving `q: &String` keeps what `r` refers to, not `r`.
        let holds_no_reference_slot = |ty: &TypeKind| !self.bc_may_hold_reference_slot(ty);
        let holds_text_slot = |ty: &TypeKind| self.type_may_contain_query(ty, TypeQuery::TextSlot);
        env.track_loan_holders(
            stmt,
            local_later,
            total_later,
            before,
            depth,
            &receiver_may_store,
            &closed_function_value,
            &may_hold_borrows,
            &is_aggregate,
            &holds_no_reference_slot,
            &holds_text_slot,
            &self.bc_stored_loans,
        );
    }

    /// The statements of `block` in the innermost scope of `env`, with
    /// flow-sensitive loan holders tracked after each one (a `for x:` body
    /// shares its scope with the loop variables).
    fn bc_block_statements(&mut self, block: &Block, env: &mut MoveEnv) {
        let depth = env.scopes.len() - 1;
        // Only variables declared in outer scopes can be live after `block`
        // exits; a local with the same name in a later sibling block is a
        // distinct binding.
        let live_out: BTreeSet<String> = self
            .bc_stmt_liveness
            .last()
            .map(|(_, live)| live.clone())
            .unwrap_or_default()
            .into_iter()
            .filter(|name| env.scopes[..depth].iter().any(|scope| scope.contains_key(name)))
            .collect();
        let (_, local_after) = Self::bc_block_live_after(&block.stmts, &BTreeSet::new());
        let (_, total_after) = Self::bc_block_live_after(&block.stmts, &live_out);
        for (index, stmt) in block.stmts.iter().enumerate() {
            let local_later = &local_after[index];
            let total_later = &total_after[index];
            let top_expr_span = match &stmt.node {
                StmtKind::ExprStmt(expr)
                | StmtKind::Var { value: Some(expr), .. }
                | StmtKind::Const { value: expr, .. }
                | StmtKind::Return(Some(expr)) => Some(strip_groups(expr).span),
                _ => None,
            };
            let before = env.loan_snapshot();
            let releases = if env.loan_holders.is_empty() {
                None
            } else {
                self.bc_release_points(stmt, local_later, env, depth)
            };
            let pushed = releases.is_some();
            self.bc_release_points.extend(releases);
            self.bc_stmt_liveness.push((top_expr_span, total_later.clone()));
            let enclosing = std::mem::take(&mut self.bc_stored_loans);
            self.bc_stmt(stmt, env);
            self.bc_stmt_liveness.pop();
            if pushed {
                self.bc_release_points.pop();
            }
            self.bc_track_loan_holders(stmt, local_later, total_later, &before, depth, env);
            self.bc_stored_loans.extend(enclosing);
        }
    }

    /// Whether control leaves the function before reaching the end of `block`.
    /// `break` and `continue` still reach later loop code, so only returns and
    /// calls typed `!` (such as `panic`) count.
    fn bc_block_exits_function(&self, block: &Block) -> bool {
        for stmt in &block.stmts {
            match &stmt.node {
                StmtKind::Break | StmtKind::Continue => return false,
                _ if self.bc_stmt_exits_function(stmt) => return true,
                _ => {}
            }
        }
        false
    }

    /// Whether control leaves `block` without reaching the code after the
    /// enclosing `if`: it exits the function, or (inside a loop) its last
    /// statement is `continue` or `break`. Moves of variables declared outside
    /// the loop are rejected inside loops anyway, so only the iteration's own
    /// locals are affected.
    fn bc_block_leaves_branch(&self, block: &Block, in_loop: bool) -> bool {
        self.bc_block_exits_function(block)
            || (in_loop
                && block
                    .stmts
                    .last()
                    .is_some_and(|stmt| matches!(stmt.node, StmtKind::Break | StmtKind::Continue)))
    }

    fn bc_stmt_exits_function(&self, stmt: &Stmt) -> bool {
        match &stmt.node {
            StmtKind::Return(_) => true,
            StmtKind::If {
                then_block,
                else_if,
                else_block: Some(else_block),
                ..
            } => {
                self.bc_block_exits_function(then_block)
                    && else_if
                        .iter()
                        .all(|(_, block)| self.bc_block_exits_function(block))
                    && self.bc_block_exits_function(else_block)
            }
            StmtKind::UnsafeBlock { body } => self.bc_block_exits_function(body),
            StmtKind::CfgBlock { condition, body } => {
                super::item_should_include(std::slice::from_ref(condition))
                    && self.bc_block_exits_function(body)
            }
            StmtKind::ExprStmt(expr) => {
                matches!(self.bc_annotated_type(expr), Some(TypeKind::Never))
            }
            _ => false,
        }
    }

    fn bc_is_string_view(&self, ty: &TypeKind) -> bool {
        match self.resolve_type_aliases(ty) {
            TypeKind::Str => true,
            TypeKind::Ref { inner } | TypeKind::MutRef { inner } => {
                matches!(inner.node, TypeKind::Str)
            }
            _ => false,
        }
    }

    /// A `str`, or the `&str` that `var c = "x"` declares.
    fn bc_is_text(&self, ty: &TypeKind) -> bool {
        match self.resolve_type_aliases(ty) {
            TypeKind::Str => true,
            TypeKind::Ref { inner } => matches!(self.resolve_type_aliases(&inner.node), TypeKind::Str),
            _ => false,
        }
    }

    /// Structural may-contain query: uncertainty retains provenance rather than
    /// proving that a generic, recursive, or unresolved value owns all its data.
    pub(super) fn retention_type_may_contain_views(&self, ty: &TypeKind) -> bool {
        self.retention_type_may_contain(ty, false)
    }

    pub(super) fn retention_type_may_contain_storage(&self, ty: &TypeKind) -> bool {
        self.retention_type_may_contain(ty, true)
    }

    fn retention_type_may_contain(&self, ty: &TypeKind, storage: bool) -> bool {
        self.type_may_contain(ty, storage, false)
    }

    /// Whether a value of `ty` may hold a reference to storage (not only
    /// `str` views): `&V`, `Option[&V]`, a struct with a `&V` field.
    pub(super) fn bc_may_hold_storage_reference(&self, ty: &TypeKind) -> bool {
        self.type_may_contain(ty, true, true)
    }

    /// Whether a value of `ty` may hold views borrowed from other owners. A
    /// checked owned String owns its text, so it holds none.
    pub(super) fn bc_may_hold_borrowed_views(&self, ty: &TypeKind) -> bool {
        self.type_may_contain(ty, false, true)
    }

    /// Whether a value of `ty` may hold the address of a reference
    /// variable's own slot (`&r` with `r: &T`, held as `&&T`): only a
    /// reference to a reference, or what may hide one (`dyn`, `fn`, unknown
    /// types). A call result or a store of another type keeps what `r`
    /// refers to, not `r` itself (plan C20a).
    fn bc_may_hold_reference_slot(&self, ty: &TypeKind) -> bool {
        self.type_may_contain_query(ty, TypeQuery::ReferenceSlot)
    }

    fn type_may_contain(&self, ty: &TypeKind, storage: bool, owned_strings: bool) -> bool {
        self.type_may_contain_query(ty, TypeQuery::Views { storage, owned_strings })
    }

    /// Drops the slots of reference variables from `origins` when `ty`
    /// cannot hold such a slot's address (see `bc_may_hold_reference_slot`).
    fn bc_without_reference_slots(
        &self,
        mut origins: BTreeSet<ViewOrigin>,
        ty: Option<&TypeKind>,
        env: &MoveEnv,
    ) -> BTreeSet<ViewOrigin> {
        let Some(ty) = ty else {
            return origins;
        };
        if self.bc_may_hold_reference_slot(ty) {
            return origins;
        }
        // `var c = "x"` is a `&str`; a `&str!` refers to its slot (`K { r:
        // &c! }`, `id(&c!)`, found in batch 25).
        let text_slot = self.type_may_contain_query(ty, TypeQuery::TextSlot);
        origins.retain(|origin| match origin {
            ViewOrigin::Owner(root) if root.field.is_none() => !env.root(root).is_some_and(|variable| {
                variable.ty.as_ref().is_some_and(|ty| match self.resolve_type_aliases(ty) {
                    TypeKind::Ref { inner } => {
                        !(text_slot && matches!(self.resolve_type_aliases(&inner.node), TypeKind::Str))
                    }
                    TypeKind::MutRef { .. } => true,
                    _ => false,
                })
            }),
            _ => true,
        });
        origins
    }

    fn bc_parameter_contains_views(&self, ty: &TypeKind) -> bool {
        self.retention_type_may_contain_views(ty)
    }

    fn bc_is_view_value(&self, ty: &TypeKind) -> bool {
        self.bc_is_string_view(ty)
            || match self.resolve_type_aliases(ty) {
                // Template T is not an aggregate place. Its result dependency is
                // retained symbolically by retention.rs and checked at concrete
                // call sites; existing generic element-read gates still apply.
                TypeKind::Named {
                    ref name,
                    ref type_args,
                } if type_args.is_empty()
                    && self
                        .current_generic_params
                        .iter()
                        .flatten()
                        .any(|parameter| parameter == name) =>
                {
                    false
                }
                // A slice is itself a borrowed view of its elements' storage
                // (a caller's array or a call's variadic buffer).
                TypeKind::Slice { .. } => true,
                TypeKind::Named { .. } | TypeKind::Array { .. } => {
                    self.retention_type_may_contain_views(ty)
                }
                // A trait object may hold whatever its concrete value holds
                // (D-037 item 4: `d.put(&x)` stores into `d`); a closure what
                // it captured (D-038 item 1).
                TypeKind::Dyn { .. } | TypeKind::Fn { .. } => true,
                _ => false,
            }
    }

    fn bc_declare_parameter(&mut self, parameter: &Param, slot: usize, env: &mut MoveEnv) {
        let ty = self.bc_specialized(parameter.ty.node.clone());
        self.bc_record_destructor_root(&ty);
        env.declare(parameter.name.clone(), Some(ty.clone()), parameter.name_span, 0);
        let mut origins = self.bc_parameter_origins(&parameter.name, &ty, slot, false, env);
        // A variadic slice's buffer belongs to this call's frame: the slice
        // (or a closure capturing it) must not outlive the call, while its
        // elements still borrow what the caller passed (D-038 item 1).
        if parameter.variadic {
            let root = env.owner_root(&parameter.name).expect("declared parameter");
            // A `...: Display` tail holds texts the caller made for this
            // call (D-024): they borrow nothing of the caller, only the
            // call's buffer (batch 5 review: a local `Array[str]` holding
            // one of them looked reached through a parameter).
            if parameter
                .attributes
                .iter()
                .any(|attribute| attribute.name == crate::parser::format::DISPLAY_VARIADIC)
            {
                env.display_tails.insert(root.binding);
                origins.clear();
            }
            origins.insert(ViewOrigin::Owner(root));
        }
        if !origins.is_empty() {
            env.set_view_origins(&parameter.name, origins);
        }
    }

    /// Whether `ty` refers to a slot that holds a text or a shared reference
    /// (`&str!`, `&T!` with `T = &i64`): what is copied out of the slot never
    /// points into it.
    fn bc_is_view_slot(&self, ty: &TypeKind) -> bool {
        match self.resolve_type_aliases(ty) {
            TypeKind::Ref { inner } | TypeKind::MutRef { inner } => {
                matches!(self.resolve_type_aliases(&inner.node), TypeKind::Ref { .. } | TypeKind::Str)
            }
            _ => false,
        }
    }

    /// What a declared parameter `name` of type `ty` reaches outside the
    /// call: the caller's storage, when it is a reference or may hold views.
    fn bc_parameter_origins(&self, name: &str, ty: &TypeKind, slot: usize, closure: bool, env: &MoveEnv) -> BTreeSet<ViewOrigin> {
        let resolved = self.resolve_type_aliases(ty);
        // A closure's parameter is checked in its body only: an owned value
        // that cannot hold borrows (`String`) reaches nothing of the caller.
        let views = if closure {
            self.bc_may_hold_borrowed_views(&resolved)
        } else {
            self.bc_parameter_contains_views(&resolved)
        };
        let reference = matches!(resolved, TypeKind::Ref { .. } | TypeKind::MutRef { .. });
        let mut origins = BTreeSet::new();
        if views || reference {
            // A `str` copied out of `&str!` points at text, never into the
            // slot it is copied from. Neither does a reference copied out of a
            // slot of references (`swap[&str]`, `swap[&i64]`, plans C20je and
            // C20km); a reference to the slot itself has its own loan.
            let reference_root = (reference && !self.bc_is_view_slot(&resolved) && !self.bc_is_string_view(&resolved))
                .then(|| env.owner_root(name).expect("declared parameter"));
            origins.insert(ViewOrigin::Parameter {
                slot,
                reference_root,
                closure,
            });
        }
        origins
    }

    fn bc_view_origins(&self, expr: &Expr, env: &MoveEnv) -> BTreeSet<ViewOrigin> {
        if let Some(value) = self.bc_reference_read_from_literal(expr) {
            return self.bc_view_origins(value, env);
        }
        let _query = OriginQuery::begin(&self.scrutinee_origins);
        let mut origins = self.bc_view_origins_inner(expr, env);
        // A value keeps a reference variable's own slot only if its type
        // can hold that address (`pass(&r)`, `Some(&r)`, but not `*pp` or
        // `R { r: *pp }`).
        origins = self.bc_without_reference_slots(origins, self.bc_annotated_type(expr).as_ref(), env);
        // A `str` result cannot point into a slice's buffer of `str`
        // headers: `first(xs)` returning `xs[0]` borrows the elements only.
        if matches!(expr.node, ExprKind::Call { .. } | ExprKind::MethodCall { .. })
            && self
                .bc_annotated_type(expr)
                .is_some_and(|ty| matches!(self.resolve_type_aliases(&ty), TypeKind::Str))
        {
            return self.bc_without_frame_buffers_for_view(origins, env);
        }
        origins
    }

    /// Drop the call-frame buffers (variadic slices, see
    /// `bc_declare_parameter`) from `origins`: what an element read out of
    /// them borrows is what the caller passed. Elements that own storage
    /// (`...xs: String`) live in the buffer itself, so a view of one still
    /// borrows it (plan C20k review: `ret xs[0].as_str()` read freed memory).
    fn bc_without_frame_buffers(&self, origins: BTreeSet<ViewOrigin>, env: &MoveEnv) -> BTreeSet<ViewOrigin> {
        self.bc_frame_buffer_filter(origins, env, false)
    }

    /// `bc_without_frame_buffers` for a view derived from an element
    /// (`xs[0].as_str()`): an element that owns storage lives in the buffer,
    /// so its view keeps the buffer borrowed. A moved-out element owns
    /// itself and does not.
    fn bc_without_frame_buffers_for_view(&self, origins: BTreeSet<ViewOrigin>, env: &MoveEnv) -> BTreeSet<ViewOrigin> {
        self.bc_frame_buffer_filter(origins, env, true)
    }

    fn bc_frame_buffer_filter(
        &self,
        mut origins: BTreeSet<ViewOrigin>,
        env: &MoveEnv,
        derived_view: bool,
    ) -> BTreeSet<ViewOrigin> {
        origins.retain(|origin| match origin {
            ViewOrigin::Owner(root) => !env.root(root).is_some_and(|var| {
                var.view_origins.contains(&ViewOrigin::Owner(root.clone()))
                    // A `...: Display` tail holds texts the caller made for
                    // this call (D-024): an element borrows the buffer, so it
                    // cannot outlive the call (plan C20ed: `ret xs[0]`
                    // returned a freed digit buffer).
                    && !env.display_tails.contains(&var.binding)
                    // A variadic parameter is declared with its element type.
                    && (!derived_view || var.ty.as_ref().is_some_and(|ty| {
                        let element = match self.resolve_type_aliases(ty) {
                            TypeKind::Slice { elem_ty } => elem_ty.node,
                            other => other,
                        };
                        !self.bc_contains_owned_storage(&element, &mut HashSet::new(), &mut 4096)
                    }))
            }),
            _ => true,
        });
        origins
    }

    /// Collect whose storage the value of `expr` may be: the root of a place,
    /// that of each place an `if`/`match` arm yields, and for an arm's own
    /// binding those of the matched value or the binding's copy (plan
    /// C20ei). `bound` holds the bindings in scope with what they stand for.
    fn bc_yielded_storage<'e>(
        &self,
        expr: &'e Expr,
        bound: &mut Vec<(String, YieldedStorage<'e>)>,
        yielded: &mut YieldedStorage<'e>,
    ) {
        let mut base = expr;
        loop {
            base = match &base.node {
                _ if self.bc_is_index_value(base) || self.bc_is_element_copy(base) => break,
                ExprKind::Group(inner)
                | ExprKind::Cast { expr: inner, .. }
                | ExprKind::Unary { op: UnaryOpKind::Deref, expr: inner }
                | ExprKind::Field { object: inner, .. }
                | ExprKind::Index { object: inner, .. } => inner,
                _ => break,
            };
        }
        match &base.node {
            ExprKind::Ident(name) => match bound.iter().rev().find(|(binding, _)| binding == name) {
                Some((_, matched)) => {
                    yielded.roots.extend(matched.roots.iter().copied());
                    yielded.lenders.extend(matched.lenders.iter().copied());
                    yielded.temporary = true;
                }
                None => yielded.roots.push(name),
            },
            ExprKind::Match { scrutinee, arms } => {
                let mut matched = YieldedStorage::default();
                self.bc_yielded_storage(scrutinee, bound, &mut matched);
                for arm in arms {
                    if matches!(self.bc_annotated_type(&arm.expr), Some(TypeKind::Never)) {
                        continue;
                    }
                    let outer = bound.len();
                    for name in pattern_all_bindings(&arm.pattern) {
                        bound.push((name, matched.clone()));
                    }
                    self.bc_yielded_storage(&arm.expr, bound, yielded);
                    bound.truncate(outer);
                }
            }
            _ if self.bc_is_text_element_copy(base) => {}
            _ => {
                yielded.temporary = true;
                // A result that holds no borrow (`first(&a)` giving a `P`)
                // was taken from nobody.
                let borrows = self.bc_annotated_type(base).is_none_or(|ty| {
                    self.bc_may_hold_storage_reference(&ty) || self.bc_may_hold_borrowed_views(&ty)
                });
                if borrows {
                    self.bc_yielded_lenders(base, bound, yielded);
                }
            }
        }
    }

    /// The locals that the call `result` got its reference from, as far as
    /// its operands name them (`a` of `a.get_ref(0)`).
    fn bc_yielded_lenders<'e>(
        &self,
        result: &'e Expr,
        bound: &mut Vec<(String, YieldedStorage<'e>)>,
        yielded: &mut YieldedStorage<'e>,
    ) {
        let operands: Vec<&Expr> = match &result.node {
            ExprKind::Call { args, named_args, .. } => {
                args.iter().chain(named_args.iter().map(|(_, value)| value)).collect()
            }
            ExprKind::MethodCall { object, args, named_args, .. } => std::iter::once(object.as_ref())
                .chain(args)
                .chain(named_args.iter().map(|(_, value)| value))
                .collect(),
            ExprKind::Try { expr } => vec![expr],
            _ => return,
        };
        for operand in operands {
            let place = match &strip_groups(operand).node {
                ExprKind::Unary { op: UnaryOpKind::Ref | UnaryOpKind::RefMut, expr } => expr,
                _ => operand,
            };
            if self.bc_annotated_type(operand).is_some_and(|ty| is_scalar_kind(&self.resolve_type_aliases(&ty))) {
                continue;
            }
            let mut lent = YieldedStorage::default();
            self.bc_yielded_storage(place, bound, &mut lent);
            yielded.lenders.extend(lent.roots.into_iter().chain(lent.lenders));
        }
    }

    /// The variables a guard could change the matched place `scrutinee`
    /// through, with the matched field of each: the place's root; the places
    /// an `if` or `match` yields; for a place behind a call's reference
    /// (`*id(r)`, `o.inner().v`) what that reference borrows and every
    /// reference it is computed from (plan C20hd).
    fn bc_scrutinee_roots(&self, scrutinee: &Expr, env: &MoveEnv) -> Vec<OwnerRoot> {
        let scrutinee = strip_casts(scrutinee);
        let mut base = projection_base(scrutinee);
        while let ExprKind::Unary { op: UnaryOpKind::Deref, expr: inner } = &base.node {
            base = projection_base(inner);
        }
        if let ExprKind::Ident(name) = &base.node {
            let field = self.bc_root_field(scrutinee, env);
            return env.owner_root(name).map(|root| OwnerRoot { field, ..root }).into_iter().collect();
        }
        let mut roots: Vec<OwnerRoot> = Vec::new();
        let mut freeze = |root: OwnerRoot| match roots.iter_mut().find(|known| known.binding == root.binding) {
            Some(known) => known.field = known.field.zip(root.field).map(|(left, right)| left | right),
            None => roots.push(root),
        };
        let reached_by_reference = self.bc_annotated_type(base).is_some_and(|ty| {
            matches!(
                self.resolve_type_aliases(&ty),
                TypeKind::Ref { .. } | TypeKind::MutRef { .. } | TypeKind::RawPtr { .. }
            )
        });
        if !reached_by_reference {
            let mut yielded = YieldedStorage::default();
            self.bc_yielded_storage(base, &mut Vec::new(), &mut yielded);
            yielded.roots.iter().filter_map(|name| env.owner_root(name)).for_each(freeze);
            return roots;
        }
        let origins = self.bc_owner_origins(base, env);
        let traced = !origins.is_empty() && origins.iter().all(|origin| origin.storage_root().is_some());
        for root in origins.iter().filter_map(|origin| origin.storage_root()) {
            freeze(root.clone());
        }
        let mut names = Vec::new();
        super::typecheck::collect_expr_identifiers(base, &mut names);
        names.sort();
        names.dedup();
        for name in &names {
            let Some(root) = env.owner_root(name) else { continue };
            let computed_from = env.root(&root).and_then(|variable| variable.ty.as_ref()).is_none_or(|ty| {
                if traced {
                    self.bc_may_hold_borrowed_views(ty)
                } else {
                    !is_primitive_scalar(&self.resolve_type_aliases(ty))
                }
            });
            if computed_from {
                freeze(root);
            }
        }
        roots
    }

    /// What the elements of a forwarded tail (`...xs`) hold: the tail's own
    /// buffer only for a `...: Display` tail, whose texts live in it (plan
    /// C20hc). A callee never returns or stores a view of an element's own
    /// storage: its body is rejected for that.
    fn bc_spread_origins(&self, tail: &Expr, env: &MoveEnv) -> BTreeSet<ViewOrigin> {
        self.bc_without_frame_buffers(self.bc_view_origins_inner(tail, env), env)
    }

    /// `a[i:j]` of an array or slice (D-043) builds a new `Array` of copies
    /// of `Copy` elements: it holds what the elements hold (their views and
    /// references), not a loan of the container (plan C20k: a fixed array of
    /// views was "a call result without result-retention facts", and an
    /// `Array[str]` slice kept the container borrowed).
    fn bc_array_slice_copy_origins(&self, expr: &Expr, env: &MoveEnv) -> Option<BTreeSet<ViewOrigin>> {
        let ExprKind::MethodCall { object, method, .. } = &expr.node else {
            return None;
        };
        if method != "__view"
            || !self.bc_annotated_type(expr).is_some_and(|ty| {
                matches!(self.resolve_type_aliases(&ty), TypeKind::Named { name, .. } if name == "Array")
            })
        {
            return None;
        }
        let container = self.bc_annotated_type(object).map(|ty| match self.resolve_type_aliases(&ty) {
            TypeKind::Ref { inner } | TypeKind::MutRef { inner } => self.resolve_type_aliases(&inner.node),
            other => other,
        })?;
        let array_like = matches!(&container, TypeKind::Array { .. } | TypeKind::Slice { .. })
            || matches!(&container, TypeKind::Named { name, .. } if name == "Array");
        // The copies do not live in a variadic slice's call-frame buffer
        // (`ret xs[:]` of `...xs: i32`; plan C20an).
        array_like.then(|| self.bc_without_frame_buffers(self.bc_view_origins(object, env), env))
    }

    /// `a.view(i, j)` of a local fixed array or a `[T]` slice (D-046) is a
    /// slice of the same storage: it borrows the array like `&a`, or holds
    /// what the receiving slice holds.
    fn bc_window_origins(&self, expr: &Expr, env: &MoveEnv) -> Option<BTreeSet<ViewOrigin>> {
        let ExprKind::MethodCall { object, method, .. } = &expr.node else {
            return None;
        };
        if method != "view"
            || !self
                .bc_annotated_type(expr)
                .is_some_and(|ty| matches!(self.resolve_type_aliases(&ty), TypeKind::Slice { .. }))
        {
            return None;
        }
        match self.bc_annotated_type(object).map(|ty| self.resolve_type_aliases(&ty))? {
            // The array's own storage, plus what its elements hold
            // (`[str; 2]`): like `&a` passed where a `[T]` is expected.
            // Whatever the element type, the slice points into the local
            // array's own register block (rows `g[i]` included).
            TypeKind::Array { .. } => {
                let mut origins = self.bc_view_origins(object, env);
                if let ExprKind::Ident(name) = &projection_base(object).node
                    && let Some(root) = env.owner_root(name)
                {
                    origins.insert(ViewOrigin::Owner(root));
                }
                Some(origins)
            }
            TypeKind::Slice { .. } => Some(self.bc_view_origins(object, env)),
            _ => None,
        }
    }

    fn bc_view_origins_inner(&self, expr: &Expr, env: &MoveEnv) -> BTreeSet<ViewOrigin> {
        // `a.get(i)` of an `Array[str]` copies the element out: like `a[i]`,
        // it points where the element points, not into the buffer (plan
        // C20dk). Use `bc_owner_origins` too so reference receivers (`r = &a;
        // r.get(0)`, `a: &Array[str]`) keep their referent's origins before
        // expanding storage-free containers.
        if let ExprKind::MethodCall { object, .. } = &strip_groups(expr).node
            && self.bc_is_array_element_copy(expr)
        {
            let mut held = self.bc_view_origins(object, env);
            held.extend(self.bc_owner_origins(object, env));
            return self.bc_expand_storage_free_str_origins(held, env);
        }
        if let Some(origins) = self.bc_window_origins(expr, env) {
            return origins;
        }
        if let Some(origins) = self.bc_array_slice_copy_origins(expr, env) {
            return origins;
        }
        // A field (or element) just moved out of its local owns its storage:
        // it is no view of the local. It still holds what it held inside the
        // local (`o = q.i` with `q: Out { i: In { s: s.as_str() } }` kept a
        // view of `s` after `s` died, plan C20by): those are the local's own
        // held origins.
        if let Some((root, path)) = field_place(expr).or_else(|| element_place(expr))
            && let Some(var) = env.lookup(&root)
            && var.moved_fields.iter().any(|(field, _)| *field == path)
        {
            let may_hold = self
                .bc_annotated_type(expr)
                .is_none_or(|ty| self.bc_may_hold_borrowed_views(&ty));
            if !may_hold {
                return BTreeSet::new();
            }
            // With an exact attribution, only what that field held (plan
            // C20cd: `const o = q.p` took what only `q.w` views).
            let capability = self
                .bc_annotated_type(expr)
                .is_none_or(|ty| self.bc_reaches_exclusive_reference(&ty));
            return match (var.exact_field_origins().filter(|_| !capability), self.bc_field_path(expr)) {
                (Some(map), Some((_, path))) => field_origins_at(&map, &path),
                _ => var.view_origins.clone(),
            };
        }
        if self
            .bc_resolved_call_name(expr)
            .is_some_and(|name| self.fresh_result_intrinsics.contains(name))
            || self.associated_trait_calls.contains(&(expr.span.start, expr.span.end))
        {
            return BTreeSet::new();
        }
        // Removing a checked owned String from a contiguous container moves
        // the element out with the storage it owns; it borrows nothing from
        // the container. (Elements that are views keep their provenance.)
        if self.bc_resolved_call_name(expr).is_some_and(|name| {
            self.resolve_symbol(name.split('<').next().unwrap_or(name))
                .is_some_and(|symbol| {
                    symbol
                        .attributes
                        .iter()
                        .any(|attribute| attribute == "contiguous_element_remove")
                })
        }) {
            let ty = self.bc_annotated_type(expr).map(|ty| self.resolve_type_aliases(&ty));
            if ty.as_ref().is_some_and(|ty| self.is_checked_owned_string(ty)) {
                return BTreeSet::new();
            }
            // An owned element moves out with what it owns (a closure's
            // environment, plan item 42; an aggregate holding closures or
            // views): it borrows what the container's elements borrow, not
            // the container. A `str` element likewise points where it pointed
            // inside the container, not into its buffer (plan C20bx:
            // `HashMap[str, V].remove` kept `self` borrowed).
            if ty.as_ref().is_some_and(|ty| !matches!(ty, TypeKind::Slice { .. }))
                && let ExprKind::MethodCall { object, .. } = &expr.node
                && let Some(container) = place_root_ident(object)
                && let Some(var) = env.lookup(container)
            {
                // A container reached through a path (`self.keys.remove(i)`)
                // holds what its root holds (plan C20bx: a hash map's
                // removal kept `self` borrowed in `HashMap[str, V]`).
                let own = env.owner_root(container).map(|root| root.binding);
                return var
                    .view_origins
                    .iter()
                    .filter(|origin| origin.storage_root().map(|root| Some(root.binding)) != Some(own))
                    .cloned()
                    .collect();
            }
        }
        // Qualified enum constructors may intentionally lack an expression
        // type annotation. Their payload roots still cross this boundary.
        if let ExprKind::MethodCall {
            object,
            method,
            args,
            named_args,
            ..
        } = &expr.node
            && matches!(&object.node, ExprKind::Ident(name)
                if self.enums.get(name).is_some_and(|info| info.variants.contains_key(method)))
            && self.bc_resolved_call_name(expr).is_none()
        {
            return args
                .iter()
                .chain(named_args.iter().map(|(_, value)| value))
                .flat_map(|value| self.bc_borrowed_argument_origins(value, env))
                .collect();
        }
        if let ExprKind::Group(inner) = &expr.node {
            return self.bc_view_origins(inner, env);
        }
        // In a specialization recheck, a local bound from such an
        // unannotated result (`const v = c[0];`) has no type either; it
        // holds what it was bound to.
        if !self.borrow_specialization.is_empty()
            && self.bc_annotated_type(expr).is_none()
            && let ExprKind::Ident(name) = &expr.node
            && let Some(var) = env.lookup(name)
            && var.ty.is_none()
        {
            return var.view_origins.clone();
        }
        // In a specialization recheck, `c[i]` through a bound `Index` has no
        // annotation of its concrete result: the implementation may lend
        // `c` itself (plan C20bx).
        if !self.borrow_specialization.is_empty()
            && self.bc_annotated_type(expr).is_none()
            && let ExprKind::Index { object, .. } = &expr.node
        {
            let mut roots = self.bc_view_origins(object, env);
            roots.extend(self.bc_owner_origins(object, env));
            return roots;
        }
        if !self
            .bc_annotated_type(expr)
            .as_ref()
            .is_some_and(|ty| self.bc_is_view_value(ty))
        {
            return BTreeSet::new();
        }
        // A call result whose type cannot hold a borrowed view (owned checked
        // Strings included) borrows nothing, whatever its retention facts say.
        if (matches!(expr.node, ExprKind::Call { .. } | ExprKind::MethodCall { .. })
                // `b[i]` of a user `index` that returns a value (plan C20is).
                || self.bc_is_index_value(expr))
            && self
                .bc_annotated_type(expr)
                .as_ref()
                .is_some_and(|ty| !self.bc_may_hold_borrowed_views(ty))
        {
            return BTreeSet::new();
        }
        // An indirect call retains what any of its closed targets retains.
        if let Some((callees, slots)) = self.bc_indirect_targets(expr)
            && let Some(retained) = self.bc_indirect_result_retention(&callees)
        {
            let mut roots = BTreeSet::new();
            for slot in retained {
                for argument in slots.get(slot).into_iter().flatten() {
                    if self.bc_str_result_through_str_reference(expr, argument) {
                        roots.extend(self.bc_call_argument_origins(expr, argument, env));
                        continue;
                    }
                    roots.extend(self.bc_borrowed_argument_origins(argument, env));
                    roots.extend(self.bc_referent_view_origins(argument, env));
                    // A result may point into a `dyn` receiver's own storage.
                    if slot == 0 && matches!(expr.node, ExprKind::MethodCall { .. }) {
                        roots.extend(self.bc_lent_receiver_origins(expr, argument, env));
                    }
                }
            }
            return roots;
        }
        let certified = || {
            let callee = self.bc_resolved_call_name(expr)?;
            let borrows = self.certified_borrows(callee)?;
            Some((self.ownership_call_argument_slots(expr, callee)?, borrows.retained))
        };
        if let Some((slots, retained)) = self
            .retention_call_slots(expr)
            .and_then(|slots| {
                Some((slots, self.retention_call_summary(expr)?.clone()))
            })
            .or_else(certified)
        {
            let mut roots = BTreeSet::new();
            for slot in &retained {
                if let Some(arguments) = slots.get(*slot) {
                    for argument in arguments {
                        roots.extend(self.bc_call_argument_origins(expr, argument, env));
                        if let ExprKind::MethodCall { object, .. } = &expr.node
                            && std::ptr::eq(*argument, object.as_ref())
                            && !self.bc_has_consuming_receiver(expr)
                        {
                            roots.extend(self.bc_lent_receiver_origins(expr, argument, env));
                        }
                    }
                }
            }
            return roots;
        }
        match &expr.node {
            ExprKind::Ident(name) => env
                .lookup(name)
                .map(|var| var.view_origins.clone())
                .unwrap_or_default(),
            // `*r` copies the referent (a `Copy` value): the copy holds what
            // the referent holds, not a loan of it (review 2026-12-09: the
            // copy lost the referent's views, and over-borrowed `l` itself).
            ExprKind::Unary { op: UnaryOpKind::Deref, expr: inner }
                if self.bc_annotated_type(inner).is_some_and(|ty| {
                    matches!(self.resolve_type_aliases(&ty), TypeKind::Ref { .. } | TypeKind::MutRef { .. })
                }) =>
            {
                if self.bc_annotated_type(expr).is_some_and(|ty| {
                    !self.bc_may_hold_borrowed_views(&ty)
                        && !matches!(self.resolve_type_aliases(&ty), TypeKind::Ref { .. } | TypeKind::MutRef { .. })
                }) {
                    return BTreeSet::new();
                }
                self.bc_deref_copy_origins(inner, env)
            }
            // `&p.a!` points to the slot of the text or reference, not where
            // that points (batch 24 review: `const q = &p.a!; ret q;` with
            // `p = &m!` of a local `m` had no origin). A `&str` is the text
            // view itself.
            ExprKind::Unary { op: op @ (UnaryOpKind::Ref | UnaryOpKind::RefMut), expr: place }
                if matches!(strip_groups(place).node, ExprKind::Field { .. } | ExprKind::Index { .. })
                    && self.bc_annotated_type(place).is_some_and(|ty| match self.resolve_type_aliases(&ty) {
                        TypeKind::Str => matches!(op, UnaryOpKind::RefMut),
                        TypeKind::Ref { .. } | TypeKind::MutRef { .. } => true,
                        _ => false,
                    }) =>
            {
                let mut origins = self.bc_owner_origins(place, env);
                origins.extend(self.bc_view_origins(place, env));
                origins
            }
            ExprKind::Group(inner)
            | ExprKind::Cast { expr: inner, .. }
            | ExprKind::Unary { expr: inner, .. }
            | ExprKind::Try { expr: inner } => self.bc_view_origins(inner, env),
            // `p.name` narrows the origin to that field of `p`.
            // An owned field moved out of a struct temporary (`mk().a`,
            // plan C20i) takes its storage along: it holds only its views.
            ExprKind::Field { .. } if self.bc_moves_temporary_field(expr) =>
            {
                let mut origins = self.bc_owner_origins(expr, env);
                origins.remove(&ViewOrigin::Temporary);
                origins
            }
            ExprKind::Field { .. } => {
                if let Some(origins) = self.bc_moved_part_origins(expr, env) {
                    return origins;
                }
                let mut origins = self.bc_owner_origins(expr, env);
                // A `str` field of a local views storage outside the local: a
                // value cannot hold a view of itself (S10), so reading the
                // field does not borrow the local (plans C20cv: `h.g = h.f`,
                // C20jr: `ret w.x` of a by-value `w` that owns another
                // field). Only a type with a `free` hook may keep text there
                // that the hook releases (`String`).
                if self.bc_annotated_type(expr).is_some_and(|ty| self.bc_is_string_view(&ty))
                    && let ExprKind::Ident(root) = &projection_base(expr).node
                    && let Some(owner) = env.owner_root(root)
                    && self.bc_field_path(expr).is_some()
                    && !self.bc_is_part_of_a_hooked_value(expr)
                {
                    origins.retain(|origin| !matches!(origin, ViewOrigin::Owner(o) if o.binding == owner.binding));
                }
                // `a.get_ref(0).s`, `(&h).s`, `r.inner.text`,
                // `self.toks.get_ref(i).text`: a `str` field read through a
                // reference to a value owning no storage points where the
                // referent's views point, not into the referent (plans C20cc,
                // C20dl).
                if self.bc_str_field_through_storage_free_reference(expr) {
                    origins = self.bc_expand_storage_free_str_origins(origins, env);
                }
                // `xs[0].v`: a field of an element, not of the buffer.
                let mut place = expr;
                let mut element = false;
                while let ExprKind::Field { object, .. } | ExprKind::Index { object, .. } = &strip_groups(place).node {
                    element |= matches!(strip_groups(place).node, ExprKind::Index { .. });
                    place = object;
                }
                if element { self.bc_without_frame_buffers(origins, env) } else { origins }
            }
            // A `str` or reference element read out of a container points
            // where the element points, never into the container's buffer
            // (plan C20l: `const v = a[0]` of an `Array[str]` kept `a`
            // borrowed).
            ExprKind::Index { object, .. }
                if self.bc_annotated_type(expr).is_some_and(|ty| {
                    matches!(
                        self.resolve_type_aliases(&ty),
                        TypeKind::Str | TypeKind::Ref { .. } | TypeKind::MutRef { .. }
                    )
                }) && self.bc_annotated_type(object).is_some_and(|ty| {
                    // Only built-in containers: a user `Index` may return a
                    // view of `self` (review of plan C20l).
                    let inner = match self.resolve_type_aliases(&ty) {
                        TypeKind::Ref { inner } | TypeKind::MutRef { inner } => {
                            self.resolve_type_aliases(&inner.node)
                        }
                        other => other,
                    };
                    match inner {
                        TypeKind::Array { .. } | TypeKind::Slice { .. } => true,
                        TypeKind::Named { name, .. } => {
                            name == "Array" && self.contiguous_element_contracts.contains_key("Array")
                        }
                        _ => false,
                    }
                }) =>
            {
                // `g.a[0]` of a by-value parameter `g`: the element is what
                // `g` holds (the caller's views), not a loan of `g` (plan
                // C20cf; `g.a` alone is the field's storage). Only a
                // parameter's origins are known complete: a `for` element
                // binding holds none of what its container's elements view
                // (review of C20cf: `for h : gs { ret h.a[0]; }` escaped).
                let parameter_held = self
                    .bc_owned_field_path_root(object)
                    .filter(|root| env.owner_root(root).is_some_and(|owner| owner.scope_depth == 0))
                    .and_then(|root| env.lookup(root))
                    .map(|var| var.view_origins.clone())
                    .filter(|held| {
                        !held.is_empty()
                            && held.iter().all(|origin| {
                                matches!(origin, ViewOrigin::Parameter { reference_root: None, closure: false, .. })
                            })
                    });
                // `a[0]` of a local fixed array attributed by element holds
                // only what that element holds (plan C20m).
                let element_held = self.bc_field_path(expr).and_then(|(name, path)| {
                    Some(field_origins_at(&env.lookup(name)?.exact_field_origins()?, &path))
                });
                let held = match parameter_held.or(element_held) {
                    Some(held) => held,
                    None => {
                        let mut origins = self.bc_view_origins(object, env);
                        if self.bc_annotated_type(object).is_some_and(|ty| {
                            matches!(
                                self.resolve_type_aliases(&ty),
                                TypeKind::Ref { .. } | TypeKind::MutRef { .. }
                            )
                        }) {
                            origins.extend(self.bc_owner_origins(object, env));
                        }
                        origins
                    }
                };
                if self
                    .bc_annotated_type(expr)
                    .is_some_and(|ty| matches!(self.resolve_type_aliases(&ty), TypeKind::Str))
                {
                    self.bc_expand_storage_free_str_origins(held, env)
                } else {
                    self.bc_without_frame_buffers(held, env)
                }
            }
            // A user `impl Index` is a method call: its result may also
            // carry what its index arguments borrow (`m[s.as_str()]`
            // returning the key; plan C20ag).
            ExprKind::Index { object, indices } if self.bc_is_user_index(expr) => {
                let mut roots = self.bc_narrow_to_element(self.bc_element_origins(object, env), expr, env);
                // Unless the implementation's result retention excludes its
                // index slot (plan C20dt: `index` returning `self.v`).
                if self.bc_user_index_retains(object, 1) {
                    for index in indices {
                        roots.extend(self.bc_borrowed_argument_origins(index, env));
                    }
                }
                roots
            }
            // A function value moves out of a local fixed array (`ret a[0]`,
            // D-048): it holds what it captured, never the array (plan C20kn).
            ExprKind::Index { object, .. }
                if element_place(expr).is_some()
                    && self
                        .bc_annotated_type(expr)
                        .is_some_and(|ty| matches!(self.resolve_type_aliases(&ty), TypeKind::Fn { .. }))
                    && self
                        .bc_annotated_type(object)
                        .is_some_and(|ty| matches!(self.resolve_type_aliases(&ty), TypeKind::Array { .. })) =>
            {
                self.bc_narrow_to_element(self.bc_view_origins(object, env), expr, env)
            }
            ExprKind::Index { object, .. } => {
                self.bc_narrow_to_element(self.bc_element_origins(object, env), expr, env)
            }
            ExprKind::MethodCall {
                object,
                args,
                named_args,
                ..
            } => {
                let mut roots = self.bc_view_origins(object, env);
                if !self.bc_has_consuming_receiver(expr) {
                    roots.extend(self.bc_lent_receiver_origins(expr, object, env));
                }
                for argument in args.iter().chain(named_args.iter().map(|(_, arg)| arg)) {
                    roots.extend(self.bc_call_argument_origins(expr, argument, env));
                }
                if !self
                    .bounded_trait_calls
                    .contains(&(expr.span.start, expr.span.end))
                    && self
                        .bc_annotated_type(expr)
                        .is_some_and(|ty| !self.bc_is_string_view(&ty))
                {
                    roots.insert(ViewOrigin::UnverifiedCall);
                }
                roots
            }
            ExprKind::Call {
                callee,
                args,
                named_args,
                ..
            } => {
                let mut roots: BTreeSet<_> = args
                    .iter()
                    .chain(named_args.iter().map(|(_, arg)| arg))
                    .flat_map(|argument| self.bc_call_argument_origins(expr, argument, env))
                    .collect();
                let constructor = matches!(&callee.node, ExprKind::Ident(variant)
                    if self.bc_is_enum_constructor(expr, variant));
                // A call through a `fn` value: its result may carry what the
                // value borrows (a closure's captured views) and what the
                // arguments borrow, nothing else (plan item 48: closure and
                // function results cannot point into their own frames), so
                // its roots are known without a summary.
                let function_value = !constructor && self.bc_is_function_value_call(expr, callee, env);
                if function_value {
                    roots.extend(self.bc_function_value_callee_origins(expr, callee, env));
                }
                if !constructor
                    && !function_value
                    && self
                        .bc_annotated_type(expr)
                        .is_some_and(|ty| !self.bc_is_string_view(&ty))
                {
                    // A missing source summary never proves an aggregate's roots.
                    roots.insert(ViewOrigin::UnverifiedCall);
                }
                roots
            }
            ExprKind::StructInit { fields, .. } => fields
                .iter()
                .flat_map(|(_, value)| self.bc_borrowed_argument_origins(value, env))
                .collect(),
            // A closure holds what its captured views and references borrow.
            // Inside another closure that may run more than once, an owned
            // capture of that closure is captured by reference into its
            // environment (it cannot move out): the inner closure borrows it
            // (review 2026-12-08: `|n| || t.id` returned a closure pointing
            // into the outer environment).
            ExprKind::Closure { params, body, .. } => {
                let mut names = Vec::new();
                super::typecheck::collect_expr_identifiers(body, &mut names);
                let mut roots = BTreeSet::new();
                for name in names.iter().filter(|name| !params.contains(name)) {
                    let Some(var) = env.lookup(name) else {
                        continue;
                    };
                    roots.extend(var.view_origins.iter().cloned());
                    let environment_capture = !env.capture_once
                        && env
                            .capture_boundary
                            .is_some_and(|boundary| env.binding_depth(name).is_some_and(|depth| depth < boundary));
                    let owned = var.ty.as_ref().is_some_and(|ty| {
                        self.bc_is_move_type(ty)
                            || self.bc_contains_owned_storage(&self.resolve_type_aliases(ty), &mut HashSet::new(), &mut 4096)
                    });
                    if environment_capture
                        && owned
                        && let Some(root) = env.owner_root(name)
                    {
                        roots.insert(ViewOrigin::Owner(root));
                    }
                }
                roots
            }
            ExprKind::ArrayLit(elements) => elements
                .iter()
                .flat_map(|value| self.bc_borrowed_argument_origins(value, env))
                .collect(),
            ExprKind::Assign { value, .. } => self.bc_view_origins(value, env),
            // A forwarded variadic tail (`...xs`) keeps the slice's origins
            // (including a `...: Display` tail's frame buffer `Owner(xs)`,
            // plan C20hc).
            ExprKind::Spread(inner) => self.bc_spread_origins(inner, env),
            ExprKind::Match { scrutinee, arms } => arms
                .iter()
                .flat_map(|arm| {
                    let arm_env = self.bc_match_arm_env(scrutinee, arms, arm, env);
                    self.bc_view_origins(&arm.expr, &arm_env)
                })
                .collect(),
            _ => BTreeSet::new(),
        }
    }

    /// What an owned part of a local holds (`w.t`, `match mk() { q: q.h }`):
    /// its consumer moves it out with its storage, as it moves the whole
    /// `w`, and no safe value views its own storage, so the part is no view
    /// of `w` (plans C20iv, C20iy).
    fn bc_moved_part_origins(&self, value: &Expr, env: &MoveEnv) -> Option<BTreeSet<ViewOrigin>> {
        let local = env.lookup(self.bc_owned_field_path_root(value)?)?;
        let ty = self.bc_annotated_type(value)?;
        // A `Copy` aggregate is copied with its storage (D-025).
        if !self.bc_is_move_type(&ty)
            && !matches!(self.resolve_type_aliases(&ty), TypeKind::Named { .. } | TypeKind::Array { .. })
        {
            return None;
        }
        let capability = self.bc_reaches_exclusive_reference(&ty);
        Some(match (local.exact_field_origins().filter(|_| !capability), self.bc_field_path(value)) {
            (Some(map), Some((_, path))) => field_origins_at(&map, &path),
            _ => local.view_origins.clone(),
        })
    }

    /// `match r` of a `&T!` variable whose arm yields no reference or view
    /// and binds at most one name reborrows `r` rather than moving it (plan
    /// C20bv); that binding then keeps `r` itself borrowed.
    /// With several bindings a freeze held by one would forbid using the
    /// others (`P { name: ref n, at: ref a }: n.push_str(..)`): such arms
    /// keep moving `r`.
    fn bc_reborrows_scrutinee(&self, scrutinee: &Expr, arm: &MatchArm) -> bool {
        pattern_all_bindings(&arm.pattern).len() <= 1
            && self.bc_is_exclusive_capability(scrutinee)
            && matches!(strip_groups(scrutinee).node, ExprKind::Ident(_))
            && self.bc_annotated_type(&arm.expr).is_some_and(|ty| {
                let ty = self.resolve_type_aliases(&ty);
                !self.bc_is_view_value(&ty)
                    && !matches!(ty, TypeKind::Ref { .. } | TypeKind::MutRef { .. })
                    && !self.bc_may_hold_borrowed_views(&ty)
            })
    }

    /// The owners of a `match` scrutinee, or (`views`) what it borrows.
    fn bc_scrutinee_origins(&self, scrutinee: &Expr, env: &MoveEnv, views: bool) -> BTreeSet<ViewOrigin> {
        let key = ScrutineeKey {
            expression: (scrutinee, scrutinee.span.start, scrutinee.span.end),
            environment: env.id.0,
            views,
        };
        if let Some(known) = self.scrutinee_origins.borrow().known.get(&key) {
            return known.clone();
        }
        let origins = if views { self.bc_view_origins(scrutinee, env) } else { self.bc_owner_origins(scrutinee, env) };
        let mut memo = self.scrutinee_origins.borrow_mut();
        if memo.queries > 0 {
            memo.known.insert(key, origins.clone());
        }
        origins
    }

    fn bc_match_arm_env(&self, scrutinee: &Expr, arms: &[MatchArm], arm: &MatchArm, env: &MoveEnv) -> MoveEnv {
        let mut arm_env = env.clone();
        arm_env.enter_scope();
        let origins = self.bc_scrutinee_origins(scrutinee, env, false);
        let mut hooked = BTreeMap::new();
        let scrutinee_ty = self.bc_annotated_type(scrutinee);
        self.bc_hooked_pattern_bindings(&arm.pattern, scrutinee_ty.as_ref(), None, &mut hooked);
        let ref_bindings = crate::parser::ast::pattern_ref_bindings(&arm.pattern);
        for (ordinal, name) in pattern_all_bindings(&arm.pattern).into_iter().enumerate() {
            let bound = self
                .annotated_exprs
                .iter()
                .rev()
                .find_map(|annotation| {
                    annotation
                        .resolved_binding
                        .as_ref()
                        .filter(|binding| {
                            binding.name == name
                                && binding.span == arm.pattern.span
                                && matches!(binding.kind, SymbolKind::Variable { .. })
                        })
                        .and(annotation.ty.clone())
                })
                .map(|ty| self.bc_specialized(ty));
            // A hidden `qo` argument the type checker refused is bound as an
            // error value (`check_qo_argument`); its borrows were reported
            // there, so they are not reported again where it crosses.
            let refused_qo_argument =
                crate::parser::ast::is_qo_argument_name(&name) && matches!(bound, Some(TypeKind::Error));
            let ty = bound.unwrap_or(TypeKind::Error);
            // Matching transfers an owned payload into this binding. Its own
            // storage is now rooted here, while embedded external loans remain
            // those of the scrutinee. Borrowed payloads still retain the
            // scrutinee's storage when no ownership transfer is established.
            // A payload that is itself only borrows (`&T`, `str`, an
            // aggregate of them) copied out of a by-value scrutinee points
            // where the scrutinee pointed, not into the scrutinee (D-037).
            let scrutinee_by_value = self.bc_annotated_type(scrutinee).is_some_and(|scrutinee_ty| {
                !matches!(self.resolve_type_aliases(&scrutinee_ty), TypeKind::Ref { .. } | TypeKind::MutRef { .. })
            });
            let borrowed_payload = scrutinee_by_value
                && self.bc_is_view_value(&ty)
                && !self.bc_contains_owned_storage(&ty, &mut HashSet::new(), &mut 4096);
            let transferred = borrowed_payload
                || (self.bc_is_move_type(&ty)
                    && self.bc_contains_owned_storage(&ty, &mut HashSet::new(), &mut 4096));
            // A `Copy` part that cannot hold a view or reference (`id: i64`)
            // is copied out and borrows nothing (a returned closure
            // capturing it was S10). A reference part (`Some(r)` of an
            // `Option[&String]`) keeps what it refers to (review of C20s).
            let plain_copy = !matches!(ty, TypeKind::Error)
                && !self.bc_is_move_type(&ty)
                && !self.bc_may_hold_borrowed_views(&ty);
            // A `ref` binding (D-047) points where the borrowed scrutinee
            // points: into `o` for `match &o`, into the caller's value for
            // a reference parameter `match s`.
            // The scrutinee's owners, without the local reference variables
            // it went through (`s` of `&Sh` is no storage of the referent).
            // A parameter origin is the caller's storage the parameter
            // reaches, so it stays (as that slot) even when its root is a
            // reference parameter (plan C20dx: `match o { Some(ref v):
            // a.push(v) }` with `o: &Option[String]` stores a view of the
            // caller's `o`).
            let reborrowed = arms.iter().all(|arm| self.bc_reborrows_scrutinee(scrutinee, arm));
            let binding_origins = if refused_qo_argument {
                BTreeSet::new()
            } else if ref_bindings.contains(&name) {
                let mut referent: BTreeSet<ViewOrigin> = origins
                    .iter()
                    .filter(|origin| {
                        !reborrowed && (matches!(origin, ViewOrigin::Parameter { closure: false, .. }) || !origin.storage_root().is_some_and(|root| {
                            env.root(root).and_then(|var| var.ty.as_ref()).is_some_and(|ty| {
                                matches!(self.resolve_type_aliases(ty), TypeKind::Ref { .. } | TypeKind::MutRef { .. })
                            })
                        }))
                    })
                    .map(|origin| match origin {
                        // The caller's storage, not the local reference
                        // variable the match consumed (`match s` of `&Sh!`).
                        ViewOrigin::Parameter { slot, closure, .. } => {
                            ViewOrigin::Parameter { slot: *slot, reference_root: None, closure: *closure }
                        }
                        other => other.clone(),
                    })
                    .collect();
                referent.extend(self.bc_scrutinee_origins(scrutinee, env, true));
                // `match &g { Some(ref p): .. }` points into `g` also when
                // `g` is `Copy` and owns no storage.
                if matches!(strip_groups(scrutinee).node, ExprKind::Unary { op: UnaryOpKind::Ref | UnaryOpKind::RefMut, .. }) {
                    referent.extend(self.bc_referent_view_origins(scrutinee, env));
                }
                referent
            } else if plain_copy {
                BTreeSet::new()
            } else if transferred {
                self.bc_scrutinee_origins(scrutinee, env, true)
            } else {
                origins.clone()
            };
            // A reborrowed `r` stays borrowed through every binding that may
            // hold a reference or view into it (plan C20bv).
            let mut binding_origins = binding_origins;
            if reborrowed
                && !refused_qo_argument
                && (self.bc_is_view_value(&ty)
                    || matches!(self.resolve_type_aliases(&ty), TypeKind::Ref { .. } | TypeKind::MutRef { .. } | TypeKind::Error)
                    || self.bc_may_hold_borrowed_views(&ty))
            {
                binding_origins.extend(origins.iter().cloned());
            }
            // No loan names an arm's binding, so what it may view is noted
            // here (`match Some(w.s.as_str()) { Some(x): h(H { r: &w.a!, v: x }) }`).
            let may_view = self.bc_is_view_value(&ty) || self.bc_may_hold_borrowed_views(&ty);
            let viewed: BTreeSet<BindingId> = binding_origins
                .iter()
                .filter(|_| may_view)
                .filter_map(ViewOrigin::storage_root)
                .filter(|root| self.bc_holder_views_its_target(scrutinee, root, env))
                .map(|root| root.binding)
                .collect();
            arm_env.declare(name.clone(), Some(ty), arm.pattern.span, ordinal);
            arm_env.set_view_origins(&name, binding_origins);
            if let Some(variable) = arm_env.lookup_mut(&name) {
                variable.views_targets = viewed;
            }
            if scrutinee_by_value
                && let Some(owner) = hooked.get(&name)
                && let Some(binding) = arm_env.lookup(&name).map(|var| var.binding)
            {
                arm_env.hook_parts.insert(binding, owner.clone());
            }
        }
        arm_env
    }

    /// An arm destroys what its pattern moved out of the scrutinee, so its
    /// value cannot view that: `match o { Some(x): x.as_str(), .. }` read the
    /// freed text of `x` (batch 19 review). For a binding that owns its value
    /// this is also the check of references and of closures that captured one;
    /// references to other bindings are rejected with the type of the `match`
    /// (`arm_lends_its_binding`).
    fn bc_reject_view_of_arm_binding(&mut self, arm: &MatchArm, arm_env: &MoveEnv) {
        if self.bc_annotated_type(&arm.expr).is_some_and(|ty| !self.bc_may_hold_borrowed_views(&ty)) {
            return;
        }
        // `Some(t): t.text` copies out a view or reference `t` stores, which
        // never points into `t` itself (batch 20 review).
        let value = strip_casts(&arm.expr);
        if matches!(projection_base(value).node, ExprKind::Ident(_))
            && matches!(value.node, ExprKind::Field { .. } | ExprKind::Index { .. })
            && !self.bc_projects_user_index(value)
            && self.bc_annotated_type(value).is_some_and(|ty| {
                matches!(self.resolve_type_aliases(&ty), TypeKind::Str | TypeKind::Ref { .. } | TypeKind::MutRef { .. })
            })
        {
            return;
        }
        // A reference, also one that a closure captured, may point to any
        // binding; a text view only to one that owns text.
        let refers = self.bc_annotated_type(&arm.expr).is_none_or(|ty| !self.bc_holds_only_text_views(&ty));
        let depth = arm_env.scopes.len() - 1;
        let mut origins = self.bc_view_origins(&arm.expr, arm_env);
        origins.extend(self.bc_borrowed_argument_origins(&arm.expr, arm_env));
        let viewed = origins.iter().filter_map(ViewOrigin::storage_root).find(|root| {
            root.scope_depth == depth
                && arm_env.root(root).is_some_and(|binding| {
                    refers
                        || binding.ty.as_ref().is_some_and(|ty| {
                            self.bc_is_move_type(ty)
                                && self.bc_contains_owned_storage(ty, &mut HashSet::new(), &mut 4096)
                        })
                })
        });
        if let Some(root) = viewed {
            let message = format!(
                "this arm would yield a string view or reference into its own binding `{0}`, which is destroyed with the arm; yield an owned value, or keep the matched value in a local and match a reference to it (`&value`) with `ref {0}`",
                root.name
            );
            self.push_error(arm.expr.span, "S10", message);
        }
    }

    /// Whether the place `expr` goes through a user `index`.
    fn bc_projects_user_index(&self, expr: &Expr) -> bool {
        match &expr.node {
            ExprKind::Group(inner) => self.bc_projects_user_index(inner),
            ExprKind::Field { object, .. } => self.bc_projects_user_index(object),
            ExprKind::Index { object, .. } => self.bc_is_user_index(expr) || self.bc_projects_user_index(object),
            _ => false,
        }
    }

    /// The checked type of the local `name` declared at `span`, from any
    /// annotated use of it.
    fn bc_binding_type(&self, name: &str, span: Span) -> Option<TypeKind> {
        self.annotated_exprs.iter().rev().find_map(|annotation| {
            annotation
                .resolved_binding
                .as_ref()
                .filter(|binding| {
                    binding.name == name
                        && binding.span == span
                        && matches!(binding.kind, SymbolKind::Variable { .. })
                })
                .and(annotation.ty.clone())
        })
        .map(|ty| self.bc_specialized(ty))
    }

    /// The bindings of `pattern` (matching a value of `ty`) inside a struct
    /// or enum pattern whose type has a `free` hook, with that type's name:
    /// the hook destroys the whole value, so they stay in place.
    pub(super) fn bc_hooked_pattern_bindings(
        &self,
        pattern: &Pattern,
        ty: Option<&TypeKind>,
        owner: Option<&str>,
        out: &mut BTreeMap<String, String>,
    ) {
        let annotated = || {
            self.annotated_exprs
                .iter()
                .rev()
                .find(|annotation| annotation.span == pattern.span)
                .and_then(|annotation| annotation.ty.clone())
                .map(|ty| self.bc_specialized(ty))
        };
        let resolved = ty.cloned().or_else(annotated).map(|ty| self.resolve_type_aliases(&ty));
        let hooked = match &resolved {
            Some(TypeKind::Named { name, .. }) if self.consuming_receiver_methods.contains(&format!("{name}.free")) => {
                Some(name.clone())
            }
            _ => None,
        };
        match &pattern.node {
            PatternKind::Bind(name) => {
                if let Some(owner) = owner {
                    out.insert(name.clone(), owner.to_string());
                }
            }
            // A `ref` binding owns nothing (it needs a borrowed scrutinee).
            PatternKind::RefBind(_) | PatternKind::Wildcard | PatternKind::Literal(_) => {}
            PatternKind::Variant { variant, sub_patterns, .. } => {
                let owner = owner.or(hooked.as_deref());
                let payloads = self.match_pattern_payload_types(resolved.as_ref(), variant).unwrap_or_default();
                for (index, sub) in sub_patterns.iter().enumerate() {
                    self.bc_hooked_pattern_bindings(sub, payloads.get(index), owner, out);
                }
            }
            PatternKind::Struct { fields, .. } => {
                let owner = owner.or(hooked.as_deref());
                for (field, sub) in fields {
                    let field_ty = resolved.as_ref().and_then(|ty| self.struct_pattern_field_type(ty, field));
                    self.bc_hooked_pattern_bindings(sub, field_ty.as_ref(), owner, out);
                }
            }
        }
    }

    /// What `*r` copies out of the referent of `r` holds: each referent's
    /// own views and references (`a` for `r = &a`, with what `a` holds).
    /// An origin that holds nothing itself is already the storage the copied
    /// view or reference points into (`*q` with `q = &w.s`,
    /// `w.s = own.as_str()`; `*v` of a `ref` binding: review of C5).
    fn bc_deref_copy_origins(&self, reference: &Expr, env: &MoveEnv) -> BTreeSet<ViewOrigin> {
        self.bc_referent_view_origins(reference, env)
            .into_iter()
            .chain(self.bc_view_origins(reference, env))
            .flat_map(|origin| match &origin {
                ViewOrigin::Owner(root) => match env.root(root).map(|var| var.view_origins.clone()) {
                    Some(held) if !held.is_empty() => held,
                    _ => BTreeSet::from([origin]),
                },
                _ => BTreeSet::from([origin]),
            })
            .collect()
    }

    /// What a call's result may borrow through one argument. A `str`
    /// result reached through `&v` with `v: str` points at the bytes `v`
    /// views, never at `v`'s own slot: no safe `str` addresses a `str`
    /// value (plan C20cf: `ret f(&v)` of a by-value `v: str` was rejected).
    fn bc_call_argument_origins(&self, call: &Expr, argument: &Expr, env: &MoveEnv) -> BTreeSet<ViewOrigin> {
        if self.bc_str_result_through_str_reference(call, argument)
            && let ExprKind::Unary { expr: inner, .. } = &strip_groups(argument).node
        {
            return self.bc_view_origins(inner, env);
        }
        if self.bc_reads_stored_reference(argument) {
            return self.bc_referent_view_origins(argument, env);
        }
        self.bc_borrowed_argument_origins(argument, env)
    }

    /// `call` yields a `str` and `argument` is `&v` (or `&v!`) of a `v`
    /// whose value owns no text: a `str` only views bytes some owner keeps
    /// (a `String`, `Bytes`), so such a result points where `v`'s views and
    /// references point, never into `v` (`v: str`; plan C20bk:
    /// `first(&arr)` returning `a[0]` of an `Array[str]`).
    fn bc_str_result_through_str_reference(&self, call: &Expr, argument: &Expr) -> bool {
        let is_str = |expr: &Expr| {
            self.bc_annotated_type(expr)
                .is_some_and(|ty| matches!(self.resolve_type_aliases(&ty), TypeKind::Str))
        };
        is_str(call)
            && matches!(&strip_groups(argument).node,
                ExprKind::Unary { op: UnaryOpKind::Ref | UnaryOpKind::RefMut, expr: inner }
                    if self.bc_annotated_type(inner).is_some_and(|ty| {
                        // `&r` of a reference variable lends its referent,
                        // which `r`'s own origins omit (plan C20cp).
                        !matches!(self.resolve_type_aliases(&ty), TypeKind::Ref { .. } | TypeKind::MutRef { .. })
                            && !self.bc_may_own_text(&ty)
                    }))
    }

    /// Whether iterating `inner_ty` via `has_next`/`next` requires exclusive
    /// (mutating) access to the iterator on each step.
    /// Whether an item of iterator `inner_ty` may view the iterator itself:
    /// it may hold a reference or slice, or a `str` of an iterator that may
    /// own text. A `str` of a view-only iterator (`Words { src: str }`)
    /// views what the iterator views, which `next` leaves alone.
    fn bc_iterator_items_may_view_iterator(&self, inner_ty: &TypeKind) -> bool {
        self.iterator_item_type(inner_ty).is_some_and(|item| {
            self.bc_may_hold_borrowed_views(&item)
                && (!self.bc_holds_only_text_views(&item)
                    || self.bc_iterator_may_own_text(inner_ty))
        })
    }

    fn bc_iterator_mutates(&self, inner_ty: &TypeKind) -> bool {
        if self.iterator_item_type(inner_ty).is_none() {
            return false;
        }
        let (shared_has, _) = self.explicit_method_receiver_capabilities(inner_ty, "has_next");
        let (shared_next, _) = self.explicit_method_receiver_capabilities(inner_ty, "next");
        !(shared_has && shared_next)
    }

    /// `bc_may_own_text` for an iterator's own fields, where a plain scalar
    /// field (a position, a count) holds no bytes safe code can view: an
    /// iterator over a `str` (`split`) yields views of what it views.
    /// An exclusive reference field (`&String!`) can reallocate its referent
    /// during `next()`, so it counts as owning mutable text too.
    fn bc_iterator_may_own_text(&self, ty: &TypeKind) -> bool {
        let TypeKind::Named { name, type_args } = self.resolve_type_aliases(ty) else {
            return true;
        };
        if self.consuming_receiver_methods.contains(&format!("{name}.free")) {
            return true;
        }
        let Some(fields) = self.struct_defs.get(&name) else {
            return self.bc_may_own_text(ty);
        };
        let parameters = self.struct_generic_params.get(&name).cloned().unwrap_or_default();
        let substitutions: HashMap<String, TypeKind> = parameters
            .into_iter()
            .zip(type_args.iter().map(|argument| argument.node.clone()))
            .collect();
        fields.iter().any(|(_, field)| {
            let field = self.resolve_type_aliases(&super::typecheck::substitute_type_kind(field, &substitutions));
            // `next` may reallocate text behind an exclusive reference at
            // any depth (`Inner { r: &String! }`, review of C20cs).
            self.bc_reaches_exclusive_reference(&field)
                || (!control_flow::is_plain_scalar(&field) && self.bc_may_own_text(&field))
        })
    }

    /// `HR { r: &a }.r` is the reference `&a` that the literal gives.
    fn bc_reference_read_from_literal<'e>(&self, expr: &'e Expr) -> Option<&'e Expr> {
        let ExprKind::Field { object, name } = &strip_groups(expr).node else {
            return None;
        };
        let ExprKind::StructInit { fields, .. } = &strip_groups(object).node else {
            return None;
        };
        let (_, value) = fields.iter().find(|(field, _)| field == name)?;
        let ty = self.bc_annotated_type(expr)?;
        matches!(self.resolve_type_aliases(&ty), TypeKind::Ref { .. } | TypeKind::MutRef { .. }).then_some(value)
    }

    fn bc_borrowed_argument_origins(&self, expr: &Expr, env: &MoveEnv) -> BTreeSet<ViewOrigin> {
        if let Some(value) = self.bc_reference_read_from_literal(expr) {
            return self.bc_borrowed_argument_origins(value, env);
        }
        let origins = self.bc_borrowed_argument_origins_inner(expr, env);
        // As in `bc_view_origins`: only a type that can hold a reference to
        // a reference keeps a reference variable's own slot (plan C20a).
        self.bc_without_reference_slots(origins, self.bc_annotated_type(expr).as_ref(), env)
    }

    fn bc_borrowed_argument_origins_inner(&self, expr: &Expr, env: &MoveEnv) -> BTreeSet<ViewOrigin> {
        if let ExprKind::Spread(inner) = &strip_groups(expr).node {
            return self.bc_spread_origins(inner, env);
        }
        if let ExprKind::Assign { value, .. } = &strip_groups(expr).node {
            return self.bc_borrowed_argument_origins(value, env);
        }
        if let Some(origins) = self.bc_array_slice_copy_origins(expr, env) {
            return origins;
        }
        // An owned field moved out of a struct temporary (`mk().a`, plan
        // C20i) owns its storage: it borrows only views it holds itself.
        if self.bc_moves_temporary_field(strip_groups(expr)) {
            return if self.bc_annotated_type(expr).is_some_and(|ty| self.bc_is_view_value(&ty)) {
                self.bc_view_origins(expr, env).into_iter().filter(|origin| *origin != ViewOrigin::Temporary).collect()
            } else {
                BTreeSet::new()
            };
        }
        // An `if`/`match` yielding a reference borrows what any arm's
        // reference borrows (each in its arm's bindings).
        // (An `if` expression's own annotation may be missing; its arms
        // decide.)
        if let ExprKind::Match { scrutinee, arms } = &strip_groups(expr).node
            && self.bc_annotated_type(expr).is_none_or(|ty| {
                matches!(self.resolve_type_aliases(&ty), TypeKind::Ref { .. } | TypeKind::MutRef { .. })
            })
        {
            return arms
                .iter()
                .flat_map(|arm| {
                    let arm_env = self.bc_match_arm_env(scrutinee, arms, arm, env);
                    self.bc_borrowed_argument_origins(&arm.expr, &arm_env)
                })
                .collect();
        }
        // `&place` borrows the place's root owner (D-037: a reference stored
        // in an aggregate or passed to a retaining call).
        if matches!(expr.node, ExprKind::Unary { op: UnaryOpKind::Ref | UnaryOpKind::RefMut, .. }) {
            return self.bc_referent_view_origins(expr, env);
        }
        if self.bc_annotated_type(expr).is_none() {
            return self.bc_view_origins(expr, env);
        }
        if self
            .bc_annotated_type(expr)
            .as_ref()
            .is_some_and(|ty| self.bc_is_view_value(ty))
        {
            return self.bc_view_origins(expr, env);
        }
        if self.bc_annotated_type(expr).as_ref().is_some_and(|ty| {
            matches!(
                self.resolve_type_aliases(ty),
                TypeKind::Ref { .. } | TypeKind::MutRef { .. }
            )
        }) {
            let mut origins = self.bc_owner_origins(expr, env);
            // `*v` with `v: &&String` copies the inner reference out: it
            // points where the referent points (review of C5:
            // `Some(ref v): keep.push(*v)` lost `own`).
            if let ExprKind::Unary { op: UnaryOpKind::Deref, expr: reference } = &strip_groups(expr).node {
                origins.extend(self.bc_deref_copy_origins(reference, env));
            }
            return origins;
        }
        // `*r` copies a `Copy` aggregate out: the copy holds what the
        // referent holds (review 2026-12-09: `const c = *r; keep = c.s;`).
        if matches!(strip_groups(expr).node, ExprKind::Unary { op: UnaryOpKind::Deref, .. }) {
            return self.bc_view_origins(expr, env);
        }
        BTreeSet::new()
    }

    /// Whether a value that the field path `place` goes through has a `free`
    /// hook, which may release what its fields point to.
    fn bc_is_part_of_a_hooked_value(&self, place: &Expr) -> bool {
        let mut place = strip_groups(place);
        while let ExprKind::Field { object, .. } = &place.node {
            place = strip_groups(object);
            let hooked = self.bc_annotated_type(place).is_none_or(|ty| match self.resolve_type_aliases(&ty) {
                TypeKind::Named { name, .. } => self.consuming_receiver_methods.contains(&format!("{name}.free")),
                _ => false,
            });
            if hooked {
                return true;
            }
        }
        false
    }

    // Borrowed fields and storage released by a consuming hook are distinct.
    // A projection from a by-value parameter with owned storage must not gain
    // the lifetime of the caller's external view parameters.
    fn bc_contains_owned_storage(
        &self,
        ty: &TypeKind,
        visiting: &mut HashSet<String>,
        fuel: &mut usize,
    ) -> bool {
        if *fuel == 0 || visiting.len() >= 64 {
            return true;
        }
        *fuel -= 1;
        let resolved = self.resolve_type_aliases(ty);
        let instance = resolved.to_string();
        match resolved {
            TypeKind::Named { name, type_args } => {
                if self
                    .consuming_receiver_methods
                    .contains(&format!("{name}.free"))
                {
                    return true;
                }
                // Keyed by the instance: `W[W[str]]` nests `W` without
                // recursing (plan C20cc: it was taken as an owner).
                let key = instance;
                if !visiting.insert(key.clone()) {
                    return true;
                }
                let parameters = self
                    .struct_generic_params
                    .get(&name)
                    .cloned()
                    .or_else(|| {
                        self.scopes
                            .first()?
                            .get(&name)
                            .map(|symbol| symbol.generic_params.clone())
                    })
                    .unwrap_or_default();
                let substitutions = parameters
                    .into_iter()
                    .zip(type_args.iter().map(|argument| argument.node.clone()))
                    .collect();
                let fields = self
                    .struct_defs
                    .get(&name)
                    .map(|fields| fields.iter().map(|(_, ty)| ty).collect::<Vec<_>>())
                    .or_else(|| {
                        self.enums
                            .get(&name)
                            .map(|info| info.variant_fields.values().flatten().collect())
                    });
                // A type parameter (`d: T`) may be instantiated with an owner
                // (audit 2026-12-08: `fn g[T: Get](d: T) str { ret d.get(); }`
                // returned a view of its own parameter).
                let unknown = fields.is_none();
                let result = unknown
                    || type_args
                        .iter()
                        .any(|arg| self.bc_contains_owned_storage(&arg.node, visiting, fuel))
                    || fields.is_some_and(|fields| {
                        // A structural substitution: resolving `T := W[str]`
                        // again without name lookup failed and counted as an
                        // owner (plan C20cc). Aliases resolve on recursion.
                        fields.into_iter().any(|field| {
                            let field = super::typecheck::substitute_type_kind(field, &substitutions);
                            self.bc_contains_owned_storage(&field, visiting, fuel)
                        })
                    });
                visiting.remove(&key);
                result
            }
            TypeKind::Array { elem_ty, .. } => self.bc_contains_owned_storage(&elem_ty.node, visiting, fuel),
            // A `[T]` slice views storage owned elsewhere (D-046): an
            // `Option[[String]]` holds no owner of its own.
            TypeKind::Slice { .. } => false,
            // A trait object owns its boxed value; a closure owns its
            // environment (review 2026-12-09: `&self.f` of a by-value
            // parameter's closure field escaped the call).
            TypeKind::Dyn { .. } | TypeKind::Fn { .. } => true,
            _ => false,
        }
    }

    /// What an element read out of `container` (`xs[i]`, `for x : xs`)
    /// borrows. An element of a variadic slice (or an alias of one) borrows
    /// what the caller passed, not the call's buffer.
    /// Narrow the whole-root owner origin of `place = a[K]` (a local fixed
    /// array, integer-literal index) to element `K`'s loan bit: the element
    /// is disjoint storage, like a field (plan C12). Other origins, a
    /// computed index and other containers stay as they are.
    fn bc_narrow_to_element(
        &self,
        origins: BTreeSet<ViewOrigin>,
        place: &Expr,
        env: &MoveEnv,
    ) -> BTreeSet<ViewOrigin> {
        let Some(element) = self.bc_root_field(place, env) else {
            return origins;
        };
        let root = match &projection_base(place).node {
            ExprKind::Ident(name) => env.owner_root(name).map(|owner| owner.binding),
            _ => None,
        };
        origins
            .into_iter()
            .map(|origin| match origin {
                ViewOrigin::Owner(owner) if Some(owner.binding) == root && owner.field.is_none() => {
                    ViewOrigin::Owner(OwnerRoot { field: Some(element), ..owner })
                }
                other => other,
            })
            .collect()
    }

    /// The container of `for x : a` / `for x : &a` when it is a local held
    /// by value (not a reference value, whose views are its referent's).
    fn bc_view_element_place<'e>(&self, iterable: &'e Expr) -> Option<&'e Expr> {
        let container = match &strip_groups(iterable).node {
            ExprKind::Unary { op: UnaryOpKind::Ref | UnaryOpKind::RefMut, expr } => expr.as_ref(),
            _ => strip_groups(iterable),
        };
        let by_value = self.bc_annotated_type(container).is_some_and(|ty| {
            !matches!(
                self.resolve_type_aliases(&ty),
                TypeKind::Ref { .. } | TypeKind::MutRef { .. } | TypeKind::RawPtr { .. }
            )
        });
        (by_value && matches!(container.node, ExprKind::Ident(_))).then_some(container)
    }

    /// The container place of `for x : a` / `for x : &a` when its elements
    /// are `str` views or references (an `Array`, fixed array or slice of
    /// them held by value, not reached through a reference variable).
    fn bc_view_element_container<'e>(&self, iterable: &'e Expr) -> Option<&'e Expr> {
        let container = match &strip_groups(iterable).node {
            ExprKind::Unary { op: UnaryOpKind::Ref | UnaryOpKind::RefMut, expr } => expr.as_ref(),
            _ => strip_groups(iterable),
        };
        let element = match self.resolve_type_aliases(&self.bc_annotated_type(container)?) {
            TypeKind::Array { elem_ty, .. } | TypeKind::Slice { elem_ty } => elem_ty.node,
            TypeKind::Named { name, type_args } if name == "Array" && type_args.len() == 1 => type_args[0].node.clone(),
            _ => return None,
        };
        matches!(
            self.resolve_type_aliases(&element),
            TypeKind::Str | TypeKind::Ref { .. } | TypeKind::MutRef { .. }
        )
        .then_some(container)
    }

    fn bc_element_origins(&self, container: &Expr, env: &MoveEnv) -> BTreeSet<ViewOrigin> {
        self.bc_without_frame_buffers(self.bc_owner_origins(container, env), env)
    }

    /// Whether `call` goes through a `fn` value rather than a named
    /// function: a local of `fn` type, a field, element or dereference, or a
    /// call returning a `fn` value.
    fn bc_is_function_value_call(&self, call: &Expr, callee: &Expr, env: &MoveEnv) -> bool {
        if self.bc_resolved_call_name(call).is_some() {
            return false;
        }
        match &strip_groups(callee).node {
            ExprKind::Ident(name) => env
                .lookup(name)
                .and_then(|var| var.ty.as_ref())
                .is_some_and(|ty| matches!(self.resolve_type_aliases(ty), TypeKind::Fn { .. })),
            ExprKind::Field { .. } | ExprKind::Index { .. } => {
                projection_root_ident(callee).and_then(|name| env.lookup(name)).is_some()
            }
            ExprKind::Unary { op: UnaryOpKind::Deref, .. } | ExprKind::Call { .. } | ExprKind::MethodCall { .. } => true,
            _ => false,
        }
    }

    /// What the result of calling a `fn` value (not a named function) may
    /// borrow from the callee: what the value itself borrows (a closure's
    /// captured views and references). A closure result never points into
    /// its own environment (`bc_reject_closure_result_escape`), so the
    /// value's storage is not borrowed (plan item 48).
    fn bc_function_value_callee_origins(
        &self,
        call: &Expr,
        callee: &Expr,
        env: &MoveEnv,
    ) -> BTreeSet<ViewOrigin> {
        if self.bc_resolved_call_name(call).is_some() {
            return BTreeSet::new();
        }
        let callee = strip_groups(callee);
        // A named function used directly has no environment. (The callee's
        // own annotation is unreliable here; a local's type comes from its
        // binding.)
        if let ExprKind::Ident(name) = &callee.node
            && !env
                .lookup(name)
                .and_then(|var| var.ty.as_ref())
                .is_some_and(|ty| matches!(self.resolve_type_aliases(ty), TypeKind::Fn { .. }))
        {
            return BTreeSet::new();
        }
        self.bc_view_origins(callee, env)
    }

    /// What a reference result may point into through one argument: what
    /// the argument borrows, and for `&place` the place's owner itself
    /// (`Bx.cb(&b)` may return `&b.f`, review 2026-12-09).
    fn bc_argument_owner_origins(&self, arg: &Expr, env: &MoveEnv) -> BTreeSet<ViewOrigin> {
        let mut origins = self.bc_borrowed_argument_origins(arg, env);
        if let ExprKind::Unary { op: UnaryOpKind::Ref | UnaryOpKind::RefMut, expr: place } = &strip_groups(arg).node
            && let ExprKind::Ident(name) = &projection_base(place).node
            // Through a reference (`&p.inner` with `p: &Point`) the place is
            // in `p`'s referent, which the borrowed origins already name.
            && !env.lookup(name).and_then(|var| var.ty.as_ref()).is_some_and(|ty| {
                matches!(self.resolve_type_aliases(ty), TypeKind::Ref { .. } | TypeKind::MutRef { .. })
            })
            && let Some(owner) = env.owner_root(name)
        {
            origins.insert(ViewOrigin::Owner(OwnerRoot { field: self.bc_root_field(place, env), ..owner }));
        }
        origins
    }

    /// `bc_argument_owner_origins`, except that a reference read out of a
    /// container (`k.pick(a[0])`) is what the element refers to, not a loan
    /// of `a`.
    fn bc_passed_reference_origins(&self, argument: &Expr, env: &MoveEnv) -> BTreeSet<ViewOrigin> {
        if self.bc_reads_stored_reference(argument) {
            return self.bc_referent_view_origins(argument, env);
        }
        self.bc_argument_owner_origins(argument, env)
    }

    /// Whether `expr` reads a reference out of a field or an element.
    fn bc_reads_stored_reference(&self, expr: &Expr) -> bool {
        matches!(strip_groups(expr).node, ExprKind::Field { .. } | ExprKind::Index { .. })
            && self.bc_annotated_type(expr).is_some_and(|ty| {
                matches!(self.resolve_type_aliases(&ty), TypeKind::Ref { .. } | TypeKind::MutRef { .. })
            })
    }

    fn bc_owner_origins(&self, expr: &Expr, env: &MoveEnv) -> BTreeSet<ViewOrigin> {
        let _query = OriginQuery::begin(&self.scrutinee_origins);
        match &expr.node {
            ExprKind::Group(inner)
            | ExprKind::Cast { expr: inner, .. }
            | ExprKind::Unary { expr: inner, .. }
            | ExprKind::Try { expr: inner } => {
                return self.bc_owner_origins(inner, env);
            }
            ExprKind::Ident(name) => {
                if let Some(var) = env.lookup(name) {
                    if !var.view_origins.is_empty() {
                        let mut roots = var.view_origins.clone();
                        // A `[T]` slice never owns its elements: they live in
                        // the caller's storage (`xs[0].as_str()` of a `[String]`
                        // parameter, plan C20k). A variadic slice's own buffer
                        // is already an origin (`bc_declare_parameter`).
                        if var.ty.as_ref().is_some_and(|ty| {
                            !matches!(self.resolve_type_aliases(ty), TypeKind::Slice { .. })
                                && self.bc_contains_owned_storage(ty, &mut HashSet::new(), &mut 4096)
                        }) {
                            roots.insert(ViewOrigin::Owner(
                                env.owner_root(name).expect("binding exists"),
                            ));
                        }
                        return roots;
                    }
                    // A struct or trait object owns storage a result may point
                    // into (`d.get()` returning `&self.n`).
                    // A fixed array owns its elements' storage too
                    // (`sa[0].as_str()`, review 2026-12-09).
                    if var.ty.as_ref().is_some_and(|ty| {
                        let resolved = self.resolve_type_aliases(ty);
                        (matches!(resolved, TypeKind::Named { .. } | TypeKind::Dyn { .. })
                            || matches!(resolved, TypeKind::Array { .. })
                                && self.bc_contains_owned_storage(&resolved, &mut HashSet::new(), &mut 4096))
                            && self.bc_is_move_type(&resolved)
                    }) {
                        return BTreeSet::from([ViewOrigin::Owner(
                            env.owner_root(name).expect("binding exists"),
                        )]);
                    }
                }
                return BTreeSet::new();
            }
            ExprKind::Field { object, .. } => {
                // A view of `p.name` borrows only that field of `p` itself
                // (field-level origins); what `p` borrows stays as it is.
                let field = self.bc_root_field(expr, env);
                let root = match &projection_base(expr).node {
                    ExprKind::Ident(name) => env.owner_root(name).map(|owner| owner.binding),
                    _ => None,
                };
                let reference_field = self.bc_reference_place_field(expr, env);
                // With an exact attribution, `q.a` holds only what that
                // field holds, not what `q.b` borrows (plan C20cd).
                let narrowed = self.bc_field_path(expr).and_then(|(name, path)| {
                    let var = env.lookup(name)?;
                    let map = var.exact_field_origins()?;
                    let held = field_origins_at(&map, &path);
                    Some((var.view_origins.clone(), held))
                });
                return self
                    .bc_owner_origins(object, env)
                    .into_iter()
                    .filter(|origin| {
                        narrowed
                            .as_ref()
                            .is_none_or(|(all, held)| !all.contains(origin) || held.contains(origin))
                    })
                    .map(|origin| match origin {
                        ViewOrigin::Owner(owner) if Some(owner.binding) == root && owner.field.is_none() => {
                            ViewOrigin::Owner(OwnerRoot { field, ..owner })
                        }
                        // Through a reference root (`b.data` with `b: &B!`)
                        // too: the referent's field (plan C20dj).
                        ViewOrigin::Parameter { slot, reference_root: Some(owner), closure }
                            if owner.field.is_none()
                                && reference_field.is_some_and(|(binding, _)| binding == owner.binding) =>
                        {
                            let field = reference_field.map(|(_, field)| field);
                            ViewOrigin::Parameter { slot, reference_root: Some(OwnerRoot { field, ..owner }), closure }
                        }
                        other => other,
                    })
                    .collect();
            }
            // The element selected from a fixed-array temporary
            // (`mks()[i].as_str()`) is destroyed after the full expression:
            // storage it owns is a temporary owner (plan item 43).
            ExprKind::Index { .. } if self.bc_is_index_value(expr) => {
                let mut roots = self.bc_view_origins(expr, env);
                if self.bc_annotated_type(expr).is_some_and(|ty| {
                    self.bc_contains_owned_storage(&self.resolve_type_aliases(&ty), &mut HashSet::new(), &mut 4096)
                }) {
                    roots.insert(ViewOrigin::Temporary);
                }
                return roots;
            }
            // `g[&w].me()`: the receiver is the reference `index` returned.
            ExprKind::Index { .. } if self.bc_is_user_index_reference(expr) => {
                return self.bc_referent_view_origins(expr, env);
            }
            ExprKind::Index { object, .. } if self.bc_is_fixed_array_temporary(object) => {
                let mut roots = self.bc_view_origins(object, env);
                if self.bc_annotated_type(expr).is_some_and(|ty| {
                    self.bc_contains_owned_storage(&self.resolve_type_aliases(&ty), &mut HashSet::new(), &mut 4096)
                }) {
                    roots.insert(ViewOrigin::Temporary);
                }
                return roots;
            }
            ExprKind::Index { object, .. } => {
                // A view of the element `a[K]` of a local fixed array
                // borrows only that element's loan bit, like a field
                // (`names[0].as_str()`, plan C12); a computed index or any
                // other container borrows the whole root.
                return self.bc_narrow_to_element(self.bc_owner_origins(object, env), expr, env);
            }
            // Qualified enum constructors can still lack a result annotation.
            // Their payload storage is nevertheless a temporary owner; do not
            // let that inference gap erase a match binding's storage origin.
            ExprKind::MethodCall {
                object,
                method,
                args,
                named_args,
                ..
            } if matches!(&object.node, ExprKind::Ident(name)
                    if self.enums.get(name).is_some_and(|info| info.variants.contains_key(method)))
                && self.bc_resolved_call_name(expr).is_none() =>
            {
                let roots: BTreeSet<_> = args
                    .iter()
                    .chain(named_args.iter().map(|(_, value)| value))
                    .flat_map(|value| self.bc_borrowed_argument_origins(value, env))
                    .collect();
                return if roots.is_empty() {
                    BTreeSet::from([ViewOrigin::Temporary])
                } else {
                    roots
                };
            }
            ExprKind::Match { scrutinee, arms } => {
                return arms
                    .iter()
                    .flat_map(|arm| {
                        let arm_env = self.bc_match_arm_env(scrutinee, arms, arm, env);
                        self.bc_owner_origins(&arm.expr, &arm_env)
                    })
                    .collect();
            }
            // The value of `(p = &w)` is the assigned one.
            // `(t = make()).as_str()` views `t`, which owns the value now.
            ExprKind::Assign { target, value } => {
                let mut origins = self.bc_owner_origins(value, env);
                if self.bc_type_of_target(target, env).is_some_and(|ty| self.bc_is_move_type(&ty)) {
                    origins.remove(&ViewOrigin::Temporary);
                    origins.extend(self.bc_owner_origins(target, env));
                    if let ExprKind::Ident(name) = &strip_groups(target).node {
                        origins.extend(env.owner_root(name).map(ViewOrigin::Owner));
                    }
                }
                return origins;
            }
            // A reference returned by a method points into what its receiver
            // or any argument lends (`k.pick(&w)` returning `w`, plan C20ju);
            // with result-retention facts, only into the retained ones.
            ExprKind::MethodCall { object, args, named_args, .. }
                if !matches!(&strip_groups(object).node, ExprKind::Ident(name) if env.lookup(name).is_none())
                    && self.bc_annotated_type(expr).is_some_and(|ty| {
                        matches!(self.resolve_type_aliases(&ty), TypeKind::Ref { .. } | TypeKind::MutRef { .. })
                    }) =>
            {
                let retained = self.bc_result_retained_arguments(expr);
                let kept = |argument: &Expr| {
                    retained.as_ref().is_none_or(|kept| kept.iter().any(|kept| std::ptr::eq(*kept, argument)))
                };
                let mut origins = self.bc_view_origins(expr, env);
                if kept(object) {
                    origins.extend(self.bc_lent_receiver_origins(expr, object, env));
                }
                for argument in args.iter().chain(named_args.iter().map(|(_, argument)| argument)) {
                    if kept(argument) {
                        origins.extend(self.bc_passed_reference_origins(argument, env));
                    }
                }
                return origins;
            }
            _ => {}
        }
        let retained = self.bc_view_origins(expr, env);
        if !retained.is_empty() {
            return retained;
        }
        match self
            .bc_annotated_type(expr)
            .as_ref()
            .map(|ty| self.resolve_type_aliases(ty))
        {
            // A temporary trait object owns its value like a struct does
            // (`mk().get()` of `fn mk() dyn Get`, audit 2026-12-08).
            Some(ty @ (TypeKind::Named { .. } | TypeKind::Dyn { .. })) if self.bc_is_move_type(&ty) => {
                BTreeSet::from([ViewOrigin::Temporary])
            }
            Some(TypeKind::Ref { .. } | TypeKind::MutRef { .. }) => match &expr.node {
                // An associated call (`Bx.cb(&b)`) names a type, not an owner:
                // its arguments are what it may point into.
                ExprKind::MethodCall { object, args, named_args, .. }
                    if matches!(&strip_groups(object).node, ExprKind::Ident(name) if env.lookup(name).is_none()) =>
                {
                    args.iter()
                        .chain(named_args.iter().map(|(_, arg)| arg))
                        .flat_map(|arg| self.bc_argument_owner_origins(arg, env))
                        .collect()
                }
                ExprKind::Call {
                    callee, args, named_args, ..
                } => {
                    let retained = self.bc_result_retained_arguments(expr);
                    args.iter()
                        .chain(named_args.iter().map(|(_, arg)| arg))
                        .filter(|arg| {
                            retained.as_ref().is_none_or(|kept| kept.iter().any(|kept| std::ptr::eq(*kept, *arg)))
                        })
                        .flat_map(|arg| self.bc_passed_reference_origins(arg, env))
                        // `f()` of a closure `|| &k` points into its environment.
                        .chain(self.bc_function_value_callee_origins(expr, callee, env))
                        .collect()
                }
                _ => BTreeSet::new(),
            },
            _ => BTreeSet::new(),
        }
    }

    fn bc_bind_view(&mut self, name: &str, value: &Expr, env: &mut MoveEnv) {
        let roots = self.bc_binding_view_origins(value, env);
        self.bc_bind_view_origins(name, value, roots, env);
    }

    /// The origins a binding of type `ty` takes from `value`. A reference
    /// (`&T`, `&T!`) borrows its referent itself (`const r: &H = &local`),
    /// not only what that referent views, so the referent cannot be returned
    /// through it (plan items 37 and 40). A `&str` is the view itself: it
    /// borrows what the `str` views, not the local holding it.
    fn bc_declared_binding_origins(&self, ty: Option<&TypeKind>, value: &Expr, env: &MoveEnv) -> BTreeSet<ViewOrigin> {
        // `const r = a[0]` of an `Array[&C]` copies the reference out: `r`
        // borrows what the array's references do, not the array (plan C20lb).
        if self.bc_is_array_index_copy(strip_groups(value))
            && self.bc_annotated_type(value).is_some_and(|ty| {
                matches!(self.resolve_type_aliases(&ty), TypeKind::Ref { inner } if !matches!(inner.node, TypeKind::Str))
            })
        {
            return self.bc_referent_view_origins(value, env);
        }
        let mut origins = self.bc_binding_view_origins(value, env);
        let slot_reference = ty.is_some_and(|ty| match self.resolve_type_aliases(ty) {
            TypeKind::Ref { inner } | TypeKind::MutRef { inner } => !matches!(inner.node, TypeKind::Str),
            _ => false,
        });
        if slot_reference {
            origins.extend(self.bc_referent_view_origins(value, env));
        }
        origins
    }

    fn bc_binding_view_origins(&self, value: &Expr, env: &MoveEnv) -> BTreeSet<ViewOrigin> {
        let is_view = self
            .bc_annotated_type(value)
            .as_ref()
            .is_some_and(|ty| self.bc_is_view_value(ty));
        if is_view {
            self.bc_view_origins(value, env)
        } else {
            self.bc_borrowed_argument_origins(value, env)
        }
    }

    fn bc_bind_view_origins(
        &mut self,
        name: &str,
        value: &Expr,
        roots: BTreeSet<ViewOrigin>,
        env: &mut MoveEnv,
    ) {
        let binding_type = env.lookup(name).and_then(|variable| variable.ty.as_ref());
        let is_reference = binding_type.is_some_and(|ty| {
            matches!(
                self.resolve_type_aliases(ty),
                TypeKind::Ref { .. } | TypeKind::MutRef { .. }
            )
        });
        let is_view = self
            .bc_annotated_type(value)
            .as_ref()
            .or(binding_type)
            .is_some_and(|ty| self.bc_is_view_value(ty))
            || (!roots.is_empty() && !is_reference);
        let binding_depth = env.binding_depth(name).expect("view binding declared");
        if is_view {
            let binding_ty = env.lookup(name).and_then(|variable| variable.ty.clone());
            self.bc_reject_views_in_drop_hook_value(binding_ty.as_ref(), &roots, value.span);
        }
        let exclusive = self.bc_exclusive_roots(&[value], env);
        if is_view && !is_reference {
            self.bc_note_exclusive_captures(&exclusive, env);
        }
        // A reference bound from an `if`/`match` (`const r = if c { &p.a }
        // else { &p.b }`) keeps the referents its arms borrowed in their own
        // scopes for as long as the binding lives.
        // The same holds for an arm inside a call argument
        // (`id(if c { &y } else { &x })`, review 2026-12-08): the roots the
        // result keeps that such an argument supplies.
        let arm_roots: BTreeSet<ViewOrigin> = match &strip_groups(value).node {
            ExprKind::Match { .. } => roots.clone(),
            // The literal ended with its part of the expression.
            ExprKind::Field { .. } if self.bc_reference_read_from_literal(value).is_some() => roots.clone(),
            ExprKind::Call { args, named_args, .. } | ExprKind::MethodCall { args, named_args, .. } => args
                .iter()
                .chain(named_args.iter().map(|(_, argument)| argument))
                // A reference another call returned (`pick(a.get_ref(0), &d)`)
                // borrowed its owner only for that call (plan C20bu).
                .filter(|argument| {
                    matches!(strip_groups(argument).node, ExprKind::Match { .. })
                        || (matches!(strip_groups(argument).node, ExprKind::Call { .. } | ExprKind::MethodCall { .. })
                            && self.bc_annotated_type(argument).is_some_and(|ty| {
                                matches!(self.resolve_type_aliases(&ty), TypeKind::Ref { .. } | TypeKind::MutRef { .. })
                            }))
                })
                .flat_map(|argument| self.bc_borrowed_argument_origins(argument, env))
                .filter(|origin| roots.iter().any(|root| same_origin_any_field(root, origin)))
                .collect(),
            _ => BTreeSet::new(),
        };
        if is_reference {
            let exclusive_reference = binding_type
                .as_ref()
                .is_some_and(|ty| matches!(self.resolve_type_aliases(ty), TypeKind::MutRef { .. }));
            for origin in &arm_roots {
                if let Some(root) = origin.storage_root() {
                    env.extend_holder_loan(root, exclusive_reference, value.span, binding_depth);
                }
            }
        }
        // A holder taking a capability from another holder or a `&T!`
        // variable (`const v = W { r: w.r }`) freezes that source.
        if is_view && !is_reference {
            for root in &exclusive {
                env.extend_holder_loan(root, true, value.span, binding_depth);
            }
        }
        // An exclusive reference returned by a call (`const r = second(&a!)`)
        // keeps the exclusive capabilities the result retains (plan item 53).
        let exclusive_binding = env
            .lookup(name)
            .and_then(|variable| variable.ty.as_ref())
            .is_some_and(|ty| matches!(self.resolve_type_aliases(ty), TypeKind::MutRef { .. }));
        // So does one read out of what a call returned (`hold(&w).r`). A
        // shared one keeps what the part it reads borrows; the loans of a
        // call result itself are `bc_loan_reference_result`'s, which knows
        // the arguments it retains (`pick(&x, &y)`, plan C20kl).
        if is_reference
            && matches!(
                projection_base(value).node,
                ExprKind::Call { .. } | ExprKind::MethodCall { .. } | ExprKind::Try { .. }
            )
        {
            if exclusive_binding {
                for root in &exclusive {
                    env.extend_holder_loan(root, true, value.span, binding_depth);
                }
            } else if matches!(strip_groups(value).node, ExprKind::Field { .. } | ExprKind::Index { .. }) {
                for root in roots.iter().filter_map(ViewOrigin::storage_root) {
                    env.extend_holder_loan(root, false, value.span, binding_depth);
                }
            } else if self
                .bc_annotated_type(value)
                .is_some_and(|ty| matches!(self.resolve_type_aliases(&ty), TypeKind::MutRef { .. }))
            {
                // `const y: &W = ex(&w!)` lends what the exclusive result
                // held, as a shared loan (batch 20 review: `w` was free).
                for root in &exclusive {
                    env.extend_holder_loan(root, false, value.span, binding_depth);
                }
            }
        }
        let holder_kind = if env
            .lookup(name)
            .and_then(|var| var.ty.as_ref())
            .is_some_and(|ty| matches!(self.resolve_type_aliases(ty), TypeKind::Fn { .. }))
        {
            "closure"
        } else {
            "string view binding"
        };
        // A reference into a temporary owner (`make().get_ref(0)`) dangles
        // after the statement.
        if is_reference && roots.contains(&ViewOrigin::Temporary) {
            self.push_error(
                value.span,
                "S10",
                format!("reference `{name}` would point into a temporary owner; keep the owner in a local binding"),
            );
        }
        // A binding whose type can hold only exclusive references (`var w =
        // W { h: h }` with `H { r: &String! }`) keeps its roots exclusively
        // borrowed, never shared: a shared loan would outlive every view
        // and freeze `w` (plan C20db).
        let exclusive_only = !is_reference
            && env
                .lookup(name)
                .and_then(|variable| variable.ty.as_ref())
                .is_some_and(|ty| !self.type_may_contain_query(ty, TypeQuery::SharedViews));
        for origin in roots.iter().filter(|_| is_view) {
            if matches!(origin, ViewOrigin::UnverifiedCall) {
                self.push_error(value.span, "S10", "cannot store an aggregate containing string views or references without source result-retention facts; rebuild the dependency from source before using this result".to_string());
            }
            if matches!(origin, ViewOrigin::Temporary) {
                self.push_error(value.span, "S10", "cannot store a string view borrowed from a temporary owner; keep the owner in a local binding".to_string());
            }
            if let Some(root) = origin.storage_root() {
                if root.scope_depth > binding_depth {
                    self.push_error(
                        value.span,
                        "S10",
                        format!("{holder_kind} `{name}` would outlive its owner `{}`", root.name),
                    );
                }
                env.extend_holder_loan(
                    root,
                    exclusive_only || exclusive.iter().any(|candidate| candidate.binding == root.binding),
                    value.span,
                    binding_depth,
                );
            }
        }
        // An exclusive parameter capability moves to the new binding. Its
        // pointee remains live even though the old capability is unavailable;
        // derived views must now freeze the receiving capability instead.
        let roots = if env
            .lookup(name)
            .and_then(|var| var.ty.as_ref())
            .is_some_and(|ty| matches!(self.resolve_type_aliases(ty), TypeKind::MutRef { .. }))
        {
            roots
                .into_iter()
                .map(|origin| match origin {
                    ViewOrigin::Parameter {
                        slot,
                        reference_root: Some(root),
                        closure,
                    } if env.root(&root).is_some_and(|var| var.moved_at.is_some()) => {
                        ViewOrigin::Parameter {
                            slot,
                            reference_root: env.owner_root(name),
                            closure,
                        }
                    }
                    other => other,
                })
                .collect()
        } else {
            roots
        };
        env.set_view_origins(name, roots);
        self.bc_note_field_origins(name, value, env);
        let viewed = self.bc_viewed_targets(value, env);
        if let Some(variable) = env.lookup_mut(name) {
            variable.views_targets = viewed;
        }
        // A copy that may carry an exclusive capability (`const a = w.r`
        // with `r: &i32!`) freezes the holder itself, so only values
        // reaching no `&T!` qualify.
        // `const r: &String = c.buf` with `buf: &String!` is a reborrow of
        // the capability: the value's type counts as well.
        let reaches = |ty: Option<TypeKind>| ty.is_none_or(|ty| self.bc_reaches_exclusive_reference(&ty));
        let carries_capability =
            reaches(env.lookup(name).and_then(|var| var.ty.clone())) || reaches(self.bc_annotated_type(value));
        let field_copy = !carries_capability
            && (self.bc_field_path(value).is_some_and(|(root, _)| {
                root != name && env.lookup(root).is_some_and(|var| var.exact_field_origins().is_some())
            }) || self.bc_str_field_through_storage_free_reference(value)
                || self.bc_is_array_element_copy(value)
                || self.bc_is_storage_free_str_index(value));
        if let Some(depth) = env.binding_depth(name) {
            env.scopes[depth].get_mut(name).expect("binding exists").field_copy = field_copy;
        }
    }

    /// Attribute a struct local's view origins to its fields when it is bound
    /// from a struct literal (see `OwnedVar::field_origins`).
    fn bc_note_field_origins(&self, name: &str, value: &Expr, env: &mut MoveEnv) {
        if !matches!(strip_groups(value).node, ExprKind::StructInit { .. } | ExprKind::ArrayLit(_)) {
            return;
        }
        let map = self.bc_value_field_origins(value, env);
        let union: BTreeSet<ViewOrigin> = map.values().flatten().cloned().collect();
        if let Some(depth) = env.binding_depth(name) {
            let variable = env.scopes[depth].get_mut(name).expect("binding exists");
            // Only an exact attribution allows strong updates.
            if variable.view_origins == union {
                variable.field_origins = Some(map);
            }
        }
    }

    /// `field_path` of a place that stays inside the local: not through a
    /// reference or pointer field (`q.r.s` with `r: &I` lands in the
    /// referent, not in `q`).
    fn bc_field_path<'e>(&self, expr: &'e Expr) -> Option<(&'e str, String)> {
        // Every object on the path is a struct (for a field) or a fixed
        // array (for an element) held inline, the root included.
        let mut place = strip_groups(expr);
        loop {
            let (object, element) = match &place.node {
                ExprKind::Field { object, .. } => (strip_groups(object), false),
                ExprKind::Index { object, .. } => (strip_groups(object), true),
                _ => break,
            };
            let ok = match &object.node {
                ExprKind::Ident(_) if !element => true,
                _ => self.bc_annotated_type(object).is_some_and(|ty| match self.resolve_type_aliases(&ty) {
                    TypeKind::Named { .. } => !element,
                    TypeKind::Array { .. } => element,
                    _ => false,
                }),
            };
            if !ok {
                return None;
            }
            place = object;
        }
        field_path(expr)
    }

    /// `a.get(i)` of the prelude `Array` returning a `str`: a copy of the
    /// element (plan C20dk).
    fn bc_is_array_element_copy(&self, expr: &Expr) -> bool {
        self.contiguous_element_contracts.contains_key("Array")
            && matches!(&strip_groups(expr).node, ExprKind::MethodCall { method, .. } if method == "get")
            && self
                .bc_resolved_call_name(strip_groups(expr))
                .is_some_and(|name| name.split('<').next() == Some("Array.get"))
            && self
                .bc_annotated_type(expr)
                .is_some_and(|ty| matches!(self.resolve_type_aliases(&ty), TypeKind::Str))
    }

    /// `a[i]` / `h.names[i]` / `r[i]` of a built-in container returning a `str`
    /// (plans C20l, C20dl).
    fn bc_is_storage_free_str_index(&self, expr: &Expr) -> bool {
        let ExprKind::Index { object, .. } = &strip_groups(expr).node else {
            return false;
        };
        self.bc_annotated_type(expr)
            .is_some_and(|ty| matches!(self.resolve_type_aliases(&ty), TypeKind::Str))
            && self.bc_annotated_type(object).is_some_and(|ty| {
                let inner = match self.resolve_type_aliases(&ty) {
                    TypeKind::Ref { inner } | TypeKind::MutRef { inner } => {
                        self.resolve_type_aliases(&inner.node)
                    }
                    other => other,
                };
                match inner {
                    TypeKind::Array { .. } | TypeKind::Slice { .. } => true,
                    TypeKind::Named { name, .. } => {
                        name == "Array" && self.contiguous_element_contracts.contains_key("Array")
                    }
                    _ => false,
                }
            })
    }

    /// Expand the origins of a `str` read directly out of a storage-free
    /// container or struct (`a.get(i)`, `r.get(i)`, `h.names[i]`,
    /// `r.inner.text`, `self.toks.get_ref(i).text`): peel reference locals,
    /// then expand each non-reference storage-free container/holder at most
    /// once (never re-expanding origins held inside it), leaving text owners
    /// (`String`, hooked buffers, raw-pointer structs) intact (plans C20dk,
    /// C20dl).
    fn bc_expand_storage_free_str_origins(
        &self,
        origins: BTreeSet<ViewOrigin>,
        env: &MoveEnv,
    ) -> BTreeSet<ViewOrigin> {
        // Phase A: peel reference-typed local roots (`r = &a`, `r2 = &r`).
        let mut peeled = BTreeSet::new();
        let mut queue: Vec<ViewOrigin> = origins.into_iter().collect();
        let mut visited_refs: BTreeSet<BindingId> = BTreeSet::new();
        while let Some(origin) = queue.pop() {
            if let ViewOrigin::Owner(root) = &origin
                && env.root(root).and_then(|var| var.ty.as_ref()).is_some_and(|ty| {
                    matches!(
                        self.resolve_type_aliases(ty),
                        TypeKind::Ref { .. } | TypeKind::MutRef { .. }
                    )
                })
            {
                if visited_refs.insert(root.binding)
                    && let Some(var) = env.root(root)
                {
                    queue.extend(var.view_origins.iter().cloned());
                }
            } else {
                peeled.insert(origin);
            }
        }
        // Phase B: expand each non-reference storage-free container/holder at
        // most once, and strip `reference_root` on storage-free reference
        // parameters.
        let mut expanded = BTreeSet::new();
        for origin in peeled {
            match &origin {
                ViewOrigin::Owner(root) => {
                    let expand = env.root(root).and_then(|var| var.ty.as_ref()).is_some_and(|ty| {
                        let resolved = self.resolve_type_aliases(ty);
                        self.bc_may_hold_borrowed_views(&resolved)
                            && !self.bc_may_own_viewed_storage(&resolved)
                    });
                    if expand {
                        if let Some(var) = env.root(root) {
                            expanded.extend(var.view_origins.iter().cloned());
                        }
                    } else {
                        expanded.insert(origin);
                    }
                }
                ViewOrigin::Parameter {
                    slot,
                    reference_root: Some(root),
                    closure,
                } => {
                    let strip = env.root(root).and_then(|var| var.ty.as_ref()).is_some_and(|ty| {
                        match self.resolve_type_aliases(ty) {
                            TypeKind::Ref { inner } | TypeKind::MutRef { inner } => {
                                let inner = self.resolve_type_aliases(&inner.node);
                                self.bc_may_hold_borrowed_views(&inner)
                                    && !self.bc_may_own_viewed_storage(&inner)
                            }
                            _ => false,
                        }
                    });
                    if strip {
                        expanded.insert(ViewOrigin::Parameter {
                            slot: *slot,
                            reference_root: None,
                            closure: *closure,
                        });
                    } else {
                        expanded.insert(origin);
                    }
                }
                _ => {
                    expanded.insert(origin);
                }
            }
        }
        self.bc_without_frame_buffers(expanded, env)
    }

    /// Where the texts lie that `origins` lead to: a variable whose texts lie
    /// elsewhere (`h` of `H { r: &c!, v: o.as_str() }`, `c` of `var c = "x"`)
    /// stands for what it holds. It cannot change while a value that names it
    /// lives, so this holds through several holders.
    fn bc_text_origins(&self, origins: BTreeSet<ViewOrigin>, env: &MoveEnv) -> BTreeSet<ViewOrigin> {
        let mut texts = BTreeSet::new();
        let mut seen = BTreeSet::new();
        let mut pending: Vec<ViewOrigin> = origins.into_iter().collect();
        while let Some(origin) = pending.pop() {
            let elsewhere = |root: &OwnerRoot| {
                env.root(root).and_then(|variable| variable.ty.as_ref()).is_some_and(|ty| !self.bc_may_reach_text(ty))
            };
            match &origin {
                ViewOrigin::Owner(root)
                    if elsewhere(root)
                        && env.root(root).and_then(|variable| variable.ty.as_ref()).is_some_and(|ty| {
                            self.bc_is_text(ty)
                                || !matches!(self.resolve_type_aliases(ty), TypeKind::Ref { .. } | TypeKind::MutRef { .. })
                        }) =>
                {
                    if seen.insert(root.binding)
                        && let Some(variable) = env.root(root)
                    {
                        pending.extend(variable.view_origins.iter().cloned());
                    }
                }
                ViewOrigin::Parameter { slot, reference_root: Some(root), closure } if elsewhere(root) => {
                    texts.insert(ViewOrigin::Parameter { slot: *slot, reference_root: None, closure: *closure });
                }
                _ => {
                    texts.insert(origin);
                }
            }
        }
        texts
    }

    /// `r.s` / `r.inner.text` with `s: str` and `r` a reference to a value
    /// owning no storage (no `String`, no `free` hook, no raw pointers): the
    /// view points where the referent's views point (plans C20cc, C20dl).
    fn bc_str_field_through_storage_free_reference(&self, expr: &Expr) -> bool {
        let ExprKind::Field { object, .. } = &strip_groups(expr).node else {
            return false;
        };
        if !self
            .bc_annotated_type(expr)
            .is_some_and(|ty| matches!(self.resolve_type_aliases(&ty), TypeKind::Str))
        {
            return false;
        }
        let mut object = object.as_ref();
        loop {
            let Some(ty) = self.bc_annotated_type(object) else {
                return false;
            };
            match self.resolve_type_aliases(&ty) {
                TypeKind::Ref { inner } | TypeKind::MutRef { inner } => {
                    return !self.bc_may_own_viewed_storage(&inner.node);
                }
                other if !self.bc_may_own_viewed_storage(&other) => {
                    if let ExprKind::Field { object: next, .. } = &strip_groups(object).node {
                        object = next.as_ref();
                    } else {
                        return false;
                    }
                }
                _ => return false,
            }
        }
    }

    /// What each part of a value holds, keyed by relative field path (`""`:
    /// the whole value): a struct literal is split into its fields, nested
    /// literals into theirs (plan C20cc: `o.i.s = "static"`).
    fn bc_value_field_origins(&self, value: &Expr, env: &MoveEnv) -> BTreeMap<String, BTreeSet<ViewOrigin>> {
        let fields: Vec<(String, &Expr)> = match &strip_groups(value).node {
            ExprKind::StructInit { fields, .. } => fields.iter().map(|(field, value)| (field.clone(), value)).collect(),
            // A fixed-array literal is split into its elements (plan C20m).
            ExprKind::ArrayLit(elements)
                if self
                    .bc_annotated_type(value)
                    .is_some_and(|ty| matches!(self.resolve_type_aliases(&ty), TypeKind::Array { .. })) =>
            {
                elements.iter().enumerate().map(|(k, value)| (format!("[{k}]"), value)).collect()
            }
            _ => return BTreeMap::from([(String::new(), self.bc_borrowed_argument_origins(value, env))]),
        };
        let mut map = BTreeMap::new();
        for (field, field_value) in fields {
            for (relative, origins) in self.bc_value_field_origins(field_value, env) {
                let key = if relative.is_empty() { field.clone() } else { format!("{field}.{relative}") };
                map.insert(key, origins);
            }
        }
        map
    }

    /// One pass over a loop's condition, body and update.
    fn bc_loop_iteration(
        &mut self,
        stmt: &Stmt,
        kind: &ForLoop,
        body: &Block,
        outer: &MoveEnv,
        loop_env: &mut MoveEnv,
    ) -> bool {
        loop_env.forget_field_origins();
        match kind {
            ForLoop::Each { vars, var_spans, iter } => {
                self.bc_record_loop_exit(loop_env);
                loop_env.enter_scope();
                for (ordinal, var) in vars.iter().enumerate() {
                    let iterable_ty = match iter {
                        ForIter::Iter(iter) => self.bc_annotated_type(iter).map(|ty| self.resolve_type_aliases(&ty)),
                        ForIter::Range { .. } => None,
                    };
                    let inner_iterable_ty = iterable_ty.as_ref().map(|ty| match ty {
                        TypeKind::Ref { inner } | TypeKind::MutRef { inner } => {
                            self.resolve_type_aliases(&inner.node)
                        }
                        other => other.clone(),
                    });
                    let iterator_item = inner_iterable_ty
                        .as_ref()
                        .and_then(|ty| self.iterator_item_type(ty));
                    // The element type: an owned element is tracked like any
                    // owned local (moves, views into it; plan C20y).
                    let ty = var_spans
                        .get(ordinal)
                        .and_then(|span| self.bc_binding_type(var, *span))
                        .or_else(|| (ordinal + 1 == vars.len()).then(|| iterator_item.clone()).flatten());
                    // The loop variable owns its item (`for x : it`): its
                    // destructor is a root like a local's (plan C20bl).
                    if let Some(ty) = &ty {
                        self.bc_record_destructor_root(ty);
                    }
                    loop_env.declare(var.clone(), ty.clone(), stmt.span, ordinal);
                    if let ForIter::Iter(iter) = iter
                        && !self.bc_moves_owned_array_elements(iter)
                    {
                        // A `Copy` element read by value (`Option[str]`)
                        // is a copy holding what the element holds, not a
                        // place in the container (plan C20z).
                        let copied_element = ty.as_ref().is_some_and(|ty| {
                            let resolved = self.resolve_type_aliases(ty);
                            !matches!(resolved, TypeKind::Ref { .. } | TypeKind::MutRef { .. } | TypeKind::RawPtr { .. })
                                && !self.bc_is_move_type(&resolved)
                        });
                        // An iterator's item moves out of the `Option` its
                        // `next` returned: one that can hold no views
                        // (`String`, numbers) borrows nothing from the
                        // iterator (plan C20bn: `for x : it` with `String`
                        // items made `x` a view of `it`).
                        let by_reference = matches!(iterable_ty, Some(TypeKind::Ref { .. } | TypeKind::MutRef { .. }));
                        let owned_iterator_item =
                            iterator_item.as_ref().is_some_and(|item| !self.bc_may_hold_borrowed_views(item));
                        // An item that may view the iterator itself
                        // (`Some(self.s.as_str())`, or any `&T` / `[T]`
                        // reference) of an iterator the loop consumes views
                        // the loop's own copy, which dies with the loop
                        // (plan C20cq: `for x : c { keep = x; }` kept a view
                        // of the freed `c.s`).
                        let may_view_iterator = iterator_item.as_ref().is_some_and(|item| {
                            !self.bc_holds_only_text_views(item)
                                || inner_iterable_ty
                                    .as_ref()
                                    .is_some_and(|ty| self.bc_iterator_may_own_text(ty))
                        });
                        let consumed_iterator = iterator_item.is_some()
                            && !owned_iterator_item
                            && !by_reference
                            && may_view_iterator;
                        // An item that may view an iterator advanced through a
                        // reference (`&c!`, `get(&c!)`, `r`, a `match` of
                        // them) lives one iteration: the next `next` may free
                        // what it views. It views a hidden owner of this
                        // iteration's scope, so it cannot be saved outside the
                        // body (review of C20cs: `match`, call and branch
                        // iterables escaped the back-edge check).
                        let iteration_item = by_reference && !owned_iterator_item && may_view_iterator;
                        // A copy of a plain value refers to nothing.
                        let plain_copy = copied_element && ty.as_ref().is_some_and(|ty| !self.bc_may_hold_borrow(ty));
                        let origins = match self.bc_view_element_container(iter) {
                            _ if owned_iterator_item || plain_copy => BTreeSet::new(),
                            _ if iteration_item => {
                                let owner = format!("<item of the iteration {ordinal}>");
                                loop_env.declare(owner.clone(), Some(TypeKind::Named { name: "String".to_string(), type_args: Vec::new() }), stmt.span, vars.len() + ordinal);
                                loop_env
                                    .owner_root(&owner)
                                    .map(|root| BTreeSet::from([ViewOrigin::Owner(root)]))
                                    .unwrap_or_else(|| BTreeSet::from([ViewOrigin::Temporary]))
                            }
                            _ if consumed_iterator => {
                                // Not `c` itself: the loop moved it.
                                let mut origins = self.bc_view_origins(iter, outer);
                                origins.insert(ViewOrigin::Temporary);
                                origins
                            }
                            // A non-owning text-view iterator (`Words { src: str, at: usize }`)
                            // yields views of what it views, never of the iterator struct itself
                            // (even when reached through a reference variable `wr = &w!`).
                            _ if iterator_item.is_some() && !may_view_iterator => self
                                .bc_element_origins(iter, outer)
                                .into_iter()
                                .flat_map(|origin| match &origin {
                                    ViewOrigin::Owner(root)
                                        // The iterator owns no text, so its
                                        // items view what it views, which is
                                        // part of what its root views (not
                                        // through a reference root, C20cp).
                                        if outer.root(root).and_then(|var| var.ty.as_ref()).is_some_and(|ty| {
                                            !matches!(
                                                    self.resolve_type_aliases(ty),
                                                    TypeKind::Ref { .. } | TypeKind::MutRef { .. }
                                                )
                                        }) =>
                                    {
                                        outer
                                            .root(root)
                                            .map(|var| var.view_origins.clone())
                                            .unwrap_or_default()
                                    }
                                    _ => BTreeSet::from([origin]),
                                })
                                .collect(),
                            // `str` or reference elements point where they
                            // point, not into the container (plan C20l).
                            Some(container) => self.bc_without_frame_buffers(self.bc_view_origins(container, outer), outer),
                            // Only a container held by value or borrowed
                            // in place (`&arr`): through a reference value
                            // (`const r = &arr; for x : r`) its views are the
                            // referent's (review of C20z). Never for a user
                            // iterator whose `next` may synthesize views from
                            // its own storage.
                            None if iterator_item.is_none()
                                && copied_element
                                && self.bc_view_element_place(iter).is_some() =>
                            {
                                let container = self.bc_view_element_place(iter).expect("checked above");
                                self.bc_without_frame_buffers(self.bc_view_origins(container, outer), outer)
                            }
                            None => self.bc_element_origins(iter, outer),
                        };
                        loop_env.set_view_origins(var, origins);
                    } else if let ForIter::Iter(iter) = iter {
                        // A consuming loop moves each owned element into the
                        // binding: it holds what the container held (review
                        // of C20bk: `for w : ws { ret take(w); }` with
                        // `W { t: str }` returned a view of a local).
                        let held = self.bc_view_origins(iter, outer);
                        if !held.is_empty() {
                            loop_env.set_view_origins(var, held);
                        }
                    }
                }
                // Holders are tracked as in any block: `forget_holder`
                // relies on copies of a rebound reference being holders.
                self.bc_block_statements(body, loop_env);
                loop_env.exit_scope();
                loop_env.prune_loan_holders();
                self.bc_join_back_edge(body, loop_env)
            }
            ForLoop::CStyle { condition, update, .. } => {
                if let Some(cond) = condition {
                    self.bc_loop_header_expr(cond, loop_env);
                    self.bc_record_loop_exit(loop_env);
                }
                self.bc_block(body, loop_env);
                let reachable = self.bc_join_back_edge(body, loop_env);
                if reachable && let Some(upd) = update {
                    self.bc_loop_header_expr(upd, loop_env);
                }
                reachable
            }
            ForLoop::Cond { condition } => {
                if let Some(cond) = condition {
                    self.bc_loop_header_expr(cond, loop_env);
                    if !matches!(strip_groups(cond).node, ExprKind::Literal(Literal::Bool(true))) {
                        self.bc_record_loop_exit(loop_env);
                    }
                }
                self.bc_block(body, loop_env);
                self.bc_join_back_edge(body, loop_env)
            }
        }
    }

    /// The condition or the update of a loop. What it assigns holds loans in
    /// the body, as after a statement.
    fn bc_loop_header_expr(&mut self, expr: &Expr, env: &mut MoveEnv) {
        self.bc_reject_assignment_of_read_reference(expr, env);
        let before = env.loan_snapshot();
        self.bc_expr(expr, env, false);
        if may_assign(expr) {
            let stmt = Spanned { node: StmtKind::ExprStmt(expr.clone()), span: expr.span };
            self.bc_track_loop_header(&stmt, &before, env);
        }
    }

    /// Record the holders of the loans that a part of a loop header made or
    /// passed on. Every variable is live there: the loop may run again.
    fn bc_track_loop_header(
        &self,
        stmt: &Stmt,
        before: &BTreeMap<(BindingId, bool), (String, Span, Option<u64>)>,
        env: &mut MoveEnv,
    ) {
        let live: BTreeSet<String> = env.scopes.iter().flat_map(|scope| scope.keys().cloned()).collect();
        let depth = env.scopes.len() - 1;
        self.bc_track_loan_holders(stmt, &live, &live, before, depth, env);
    }

    /// `show(id(r), (r = &b).n + eat(a))`: an evaluated operand keeps what it
    /// refers to until its expression ends, but the loan belongs to the
    /// variable `r` it was read from. A later operand cannot give `r` another
    /// reference or view.
    fn bc_reject_assignment_of_read_reference(&mut self, expr: &Expr, env: &MoveEnv) {
        if !may_assign(expr) {
            return;
        }
        let mut assigned = Vec::new();
        self.bc_collect_assigned_after_read(expr, env, &mut assigned);
        for (name, at) in assigned {
            // A variable that borrows nothing ends no loan, unless the
            // expression itself gave it one before.
            let borrows = env.lookup(&name).is_none_or(|variable| {
                !variable.view_origins.is_empty()
                    || env.loan_holders.values().flatten().any(|(holder, _)| *holder == variable.binding)
            });
            if !borrows && !self.bc_gives_borrow_to(expr, &name) {
                continue;
            }
            let message = format!(
                "cannot assign `{name}` here: {READ_BEFORE_ASSIGNMENT} may still use what `{name}` held; assign it in its own statement"
            );
            if !self.errors.iter().any(|error| error.span.start == at.start && error.span.end == at.end && error.message == message) {
                self.push_error(at, "S10", message);
            }
        }
    }

    /// Whether `expr` may give the variable `name` a reference or a view before
    /// it assigns it last: by another assignment or an exclusive use of it.
    fn bc_gives_borrow_to(&self, expr: &Expr, name: &str) -> bool {
        fn uses<'e>(expr: &'e Expr, visit: &mut dyn FnMut(&Expr)) {
            visit(expr);
            for child in crate::parser::captures::children(expr) {
                uses(child, visit);
            }
            for value in crate::parser::format::placeholder_values(expr) {
                uses(&value, visit);
            }
        }
        let (mut assignments, mut may_borrow, mut exclusive) = (0, false, false);
        uses(expr, &mut |expr| match &expr.node {
            ExprKind::Assign { target, value } if assigned_variable(target) == Some(name) => {
                assignments += 1;
                may_borrow |= !matches!(strip_groups(value).node, ExprKind::Literal(_));
            }
            ExprKind::Unary { op: UnaryOpKind::RefMut, expr } => exclusive |= assigned_variable(expr) == Some(name),
            ExprKind::MethodCall { object, .. } => {
                exclusive |= assigned_variable(object) == Some(name)
                    && self
                        .latest_annotation(expr.span)
                        .and_then(|annotation| annotation.declared_fn())
                        .is_none_or(|method| self.explicit_exclusive_receiver_methods.contains(method));
            }
            _ => {}
        });
        exclusive || (assignments > 1 && may_borrow)
    }

    fn bc_collect_assigned_after_read(&self, expr: &Expr, env: &MoveEnv, assigned: &mut Vec<(String, Span)>) {
        let operands = self.bc_operands_in_order(expr);
        for (position, (operand, _)) in operands.iter().enumerate().skip(1) {
            for target in assignments_within(operand) {
                if let Some(name) = assigned_variable(&target)
                    && self.bc_type_of_target(&target, env).is_none_or(|ty| self.bc_may_hold_borrow(&ty))
                    && operands[..position].iter().any(|(earlier, by_place)| {
                        let mut read = Vec::new();
                        super::typecheck::collect_expr_identifiers(earlier, &mut read);
                        read.iter().any(|read| read == name)
                            && (self.bc_may_hold_any_borrow(earlier) || self.bc_is_read_through_reference(earlier, *by_place))
                    })
                {
                    assigned.push((name.to_string(), target.span));
                }
            }
        }
        for child in crate::parser::captures::children(expr) {
            self.bc_collect_assigned_after_read(child, env, assigned);
        }
        for value in crate::parser::format::placeholder_values(expr) {
            self.bc_collect_assigned_after_read(&value, env, assigned);
        }
    }

    /// The operands of `expr` whose values wait for the later ones, in the
    /// order they run, and whether each is used in place (a receiver, an
    /// operand of an operator or text that is shown) or taken by value.
    fn bc_operands_in_order(&self, expr: &Expr) -> Vec<(Expr, bool)> {
        let taken = |values: &mut dyn Iterator<Item = &Expr>| values.map(|value| (value.clone(), false)).collect::<Vec<_>>();
        match &expr.node {
            ExprKind::Literal(_) => crate::parser::format::placeholder_values(expr).into_iter().map(|value| (value, true)).collect(),
            ExprKind::Binary { op: BinOpKind::AndAnd | BinOpKind::OrOr, .. } => Vec::new(),
            ExprKind::Binary { left, right, .. } => vec![((**left).clone(), true), ((**right).clone(), true)],
            ExprKind::Call { callee, args, named_args, .. } => {
                taken(&mut std::iter::once(&**callee).chain(args).chain(named_args.iter().map(|(_, value)| value)))
            }
            ExprKind::MethodCall { object, args, named_args, .. } => {
                let mut operands = Vec::new();
                if !self.bc_finds_receiver_after_arguments(expr, object) {
                    let by_value = self
                        .latest_annotation(expr.span)
                        .and_then(|annotation| self.resolve_symbol(annotation.declared_fn()?))
                        .and_then(|method| method.params.into_iter().next())
                        .is_some_and(|receiver| !matches!(receiver, TypeKind::Ref { .. } | TypeKind::MutRef { .. }));
                    operands.push(((**object).clone(), !by_value));
                }
                operands.extend(taken(&mut args.iter().chain(named_args.iter().map(|(_, value)| value))));
                operands
            }
            ExprKind::StructInit { fields, .. } => taken(&mut fields.iter().map(|(_, value)| value)),
            ExprKind::ArrayLit(elements) => taken(&mut elements.iter()),
            ExprKind::Index { object, indices } => {
                let mut operands = vec![((**object).clone(), true)];
                operands.extend(taken(&mut indices.iter()));
                operands
            }
            _ => Vec::new(),
        }
    }

    /// The type of the target of an assignment. A variable has no annotation
    /// there, since it is not read.
    fn bc_type_of_target(&self, target: &Expr, env: &MoveEnv) -> Option<TypeKind> {
        self.bc_annotated_type(target).or_else(|| match &strip_groups(target).node {
            ExprKind::Ident(name) => env.lookup(name)?.ty.clone(),
            _ => None,
        })
    }

    fn bc_may_hold_borrow(&self, ty: &TypeKind) -> bool {
        self.bc_may_hold_borrowed_views(ty) || self.bc_may_hold_storage_reference(ty)
    }

    /// Whether the value of `expr` may hold a reference or a view.
    fn bc_may_hold_any_borrow(&self, expr: &Expr) -> bool {
        self.bc_annotated_type(expr).is_none_or(|ty| self.bc_may_hold_borrow(&ty))
    }

    /// Whether the operand `place` stays in the storage that a reference
    /// points to: `r.name` of `r: &W`, used in place or shown.
    fn bc_is_read_through_reference(&self, place: &Expr, by_place: bool) -> bool {
        let stays = self.bc_annotated_type(place).is_none_or(|ty| {
            if by_place { !is_scalar_kind(&self.resolve_type_aliases(&ty)) } else { self.bc_is_move_type(&ty) }
        });
        let mut place = strip_casts(place);
        while stays {
            place = match &place.node {
                ExprKind::Field { object, .. } | ExprKind::Index { object, .. } => strip_casts(object),
                ExprKind::Unary { op: UnaryOpKind::Deref, .. } => return true,
                _ => return false,
            };
            if self.bc_annotated_type(place).is_some_and(|ty| {
                matches!(
                    self.resolve_type_aliases(&ty),
                    TypeKind::Ref { .. } | TypeKind::MutRef { .. } | TypeKind::RawPtr { .. }
                )
            }) {
                return true;
            }
        }
        false
    }

    fn bc_loan_view_argument(&self, value: &Expr, env: &mut MoveEnv) {
        // A primitive scalar (`*a.get_ref(0)` of `i32`) is a copy: it holds
        // no address, so it keeps nothing borrowed for the call.
        if self
            .bc_annotated_type(value)
            .is_some_and(|ty| is_primitive_scalar(&self.resolve_type_aliases(&ty)))
        {
            return;
        }
        let depth = env.scopes.len().saturating_sub(1);
        let mut origins = self.bc_view_origins(value, env);
        // A reference chosen by an `if`/`match` borrowed its referent only
        // inside the arm; the call holds it (audit 2026-12-08:
        // `put(&s!, if c { &s } else { &t })` aliased `s`).
        // So did one read out of a temporary (`two(B { r: &w }.r, eat(w))`).
        if matches!(strip_groups(value).node, ExprKind::Match { .. })
            && self.bc_annotated_type(value).is_none_or(|ty| {
                matches!(self.resolve_type_aliases(&ty), TypeKind::Ref { .. } | TypeKind::MutRef { .. })
            })
            || self.bc_reads_reference_from_temporary(value)
            || matches!(strip_casts(value).node, ExprKind::Try { .. })
        {
            origins.extend(self.bc_referent_view_origins(value, env));
        }
        let place_field = self.bc_reference_place_field(value, env);
        for origin in origins {
            if let Some(root) = origin.storage_root()
                && let Some(var) = env.root_mut(root)
            {
                let field = match place_field {
                    Some((binding, field)) if binding == root.binding && root.field.is_none() => Some(field),
                    _ => root.field,
                };
                // Only the `&c!` that lent a text variable refers to it.
                if var.exclusive_borrow.is_some() && var.holds_text() {
                    continue;
                }
                if let Some(loan) = &mut var.shared_borrow {
                    loan.scope_depth = loan.scope_depth.min(depth);
                    loan.join_field(field);
                } else {
                    var.shared_borrow = Some(Loan { field, ..Loan::whole(value.span, depth) });
                }
            }
        }
    }

    /// Whether a value of the type of `value` is a scalar or a plain block:
    /// loading it copies all of it.
    fn bc_is_plain_value(&self, value: &Expr) -> bool {
        self.bc_annotated_type(value).is_some_and(|ty| {
            let ty = self.resolve_type_aliases(&ty);
            !matches!(
                ty,
                TypeKind::Str
                    | TypeKind::Bytes
                    | TypeKind::Ref { .. }
                    | TypeKind::MutRef { .. }
                    | TypeKind::Slice { .. }
            ) && crate::runtime_layout::runtime_move_kind(&ty) == crate::runtime_layout::MoveKind::Plain
        })
    }

    /// `bc_loan_observation` of a place that is written, not loaded: a plain
    /// block in it (`w.arr` of `w.arr[0] = eat(w)`) lies in the storage of
    /// what holds it (batch 20 review: the write went into the freed `w`).
    fn bc_loan_place(&self, place: &Expr, env: &mut MoveEnv) {
        let mut holder = strip_groups(place);
        if !self.bc_is_plain_value(holder) {
            return self.bc_loan_observation(place, env);
        }
        let saved = env.field_access;
        while self.bc_is_plain_value(holder) {
            let (outer, field) = match &holder.node {
                ExprKind::Field { object, name } => {
                    let object = strip_groups(object);
                    let field = match &object.node {
                        ExprKind::Ident(root) => Some(self.bc_field_bit(env, root, name)),
                        _ => None,
                    };
                    (object, field)
                }
                ExprKind::Index { object, indices } => {
                    let object = strip_groups(object);
                    let field = match &object.node {
                        ExprKind::Ident(root) => self.bc_element_bit(env, root, indices),
                        _ => None,
                    };
                    (object, field)
                }
                ExprKind::Unary { op: UnaryOpKind::Deref, expr: reference } => (strip_groups(reference), None),
                // A plain local keeps its address in the frame.
                _ => {
                    env.field_access = saved;
                    return;
                }
            };
            holder = outer;
            env.field_access = field;
        }
        self.bc_loan_observation(holder, env);
        env.field_access = saved;
    }

    /// Retain storage needed by an evaluated operand until its surrounding
    /// operation commits. The caller supplies a synthetic evaluation scope;
    /// these loans do not imply that an opaque callee retains no references.
    fn bc_loan_observation(&self, value: &Expr, env: &mut MoveEnv) {
        // A field (or element, D-048) just moved out of its local is an
        // independent owner.
        if let Some((root, path)) = field_place(value).or_else(|| element_place(value))
            && env
                .lookup(&root)
                .is_some_and(|var| var.moved_fields.iter().any(|(field, _)| *field == path))
        {
            return;
        }
        if self.bc_is_plain_value(value) {
            return; // Loaded scalars and plain blocks no longer need their owner.
        }
        self.bc_loan_view_argument(value, env);
        let mut origins = self.bc_owner_origins(value, env);
        if let Some(name) = assignment_root_ident(value)
            && env
                .lookup(name)
                .and_then(|var| var.ty.as_ref())
                .is_some_and(|ty| {
                    crate::runtime_layout::runtime_move_kind(&self.resolve_type_aliases(ty))
                        == crate::runtime_layout::MoveKind::Owned
                        && self.bc_is_move_type(ty)
                })
            && let Some(root) = env.owner_root(name)
        {
            // Observing `p.last` pins only that field of `p`.
            let field = self.bc_root_field(value, env);
            origins.insert(ViewOrigin::Owner(OwnerRoot { field, ..root }));
        }
        // Observing the root of `p.last` (a place projection) concerns only
        // that field (`env.field_access`).
        if let ExprKind::Ident(name) = &strip_groups(value).node
            && let Some(field) = env.field_access
            && let Some(root) = env.owner_root(name)
        {
            origins = origins
                .into_iter()
                .map(|origin| match origin {
                    ViewOrigin::Owner(owner) if owner.binding == root.binding && owner.field.is_none() => {
                        ViewOrigin::Owner(OwnerRoot { field: Some(field), ..owner })
                    }
                    other => other,
                })
                .collect();
        }
        let observes_string = self
            .bc_annotated_type(value)
            .is_some_and(|ty| self.is_checked_owned_string(&self.resolve_type_aliases(&ty)));
        let depth = env.scopes.len().saturating_sub(1);
        let place_field = self.bc_reference_place_field(value, env);
        for origin in origins {
            if let Some(root) = origin.storage_root()
                && let Some(var) = env.root_mut(root)
            {
                let field = match place_field {
                    Some((binding, field)) if binding == root.binding && root.field.is_none() => Some(field),
                    _ => root.field,
                };
                let pending = if observes_string {
                    &mut var.shared_borrow
                } else {
                    &mut var.pending_storage
                };
                match pending {
                    Some(loan) => {
                        loan.scope_depth = loan.scope_depth.min(depth);
                        loan.join_field(field);
                    }
                    loan @ None => *loan = Some(Loan { field, ..Loan::whole(value.span, depth) }),
                }
            }
        }
        // A selected callable is still a read of one of these bindings. Unlike
        // view provenance, callable handles do not otherwise publish roots.
        match &value.node {
            ExprKind::Group(inner)
            | ExprKind::Cast { expr: inner, .. }
            | ExprKind::Try { expr: inner } => self.bc_loan_observation(inner, env),
            ExprKind::Match { arms, .. } => {
                for arm in arms {
                    self.bc_loan_observation(&arm.expr, env);
                }
            }
            ExprKind::Assign { target, .. } => self.bc_loan_observation(target, env),
            _ => {}
        }
    }

    /// Evaluate destination operands in source order without reading its old
    /// value. A fixed-array slot remains real storage; only heap-dependent
    /// bases/views are loaned, so scalar updates within that array stay valid.
    /// The loan bit of `field` of the local `root`: its declaration index in
    /// the root's struct (through a reference too). Indexes past 63 and
    /// unknown layouts share bit 63, which only adds conflicts.
    fn bc_field_bit(&self, env: &MoveEnv, root: &str, field: &str) -> u64 {
        let index = env
            .lookup(root)
            .and_then(|var| var.ty.as_ref())
            .map(|ty| match self.resolve_type_aliases(ty) {
                TypeKind::Ref { inner } | TypeKind::MutRef { inner } => self.resolve_type_aliases(&inner.node),
                other => other,
            })
            .and_then(|ty| match ty {
                TypeKind::Named { name, .. } => self.struct_defs.get(&name)?.iter().position(|(declared, _)| declared == field),
                _ => None,
            })
            .unwrap_or(63);
        1 << index.min(63)
    }

    /// The first-level field of a `root.a.b` place (`a`) as a loan bit, or
    /// the element of a local fixed array selected by a constant index
    /// (`a[1]`, `a[1].f`, `a[1][0]` -> bit 1; plan C2); `None` when the place
    /// is the root itself or reaches it through a computed index or a
    /// dereference.
    fn bc_root_field(&self, place: &Expr, env: &MoveEnv) -> Option<u64> {
        if let Some((root, path)) = field_place(strip_groups(place)) {
            return Some(self.bc_field_bit(env, &root, path.split('.').next().unwrap_or(&path)));
        }
        match &strip_groups(place).node {
            ExprKind::Field { object, .. } => self.bc_root_field(object, env),
            ExprKind::Index { object, indices } => match &strip_groups(object).node {
                ExprKind::Ident(root) => self.bc_element_bit(env, root, indices),
                // `s.arr[i]` stays within field `arr`; `a[0][j]` within `a[0]`.
                _ => self.bc_root_field(object, env),
            },
            _ => None,
        }
    }

    /// For a place `b.f..` rooted at a reference variable `b` (`&T!`,
    /// `&T`, `self`) whose referent is a struct none of whose fields can
    /// hold borrowed views: `b`'s binding and the (substituted) type of the
    /// first field `f` (plan C20dj). Such a referent cannot store a view of
    /// its own storage (`p.names.push(p.s.as_str())` needs a view-holding
    /// field), so its fields are disjoint storage for loans.
    fn bc_reference_owning_field(&self, place: &Expr, env: &MoveEnv) -> Option<(BindingId, TypeKind)> {
        let var = env.lookup(projection_root_ident(place)?)?;
        let pointee = match self.resolve_type_aliases(var.ty.as_ref()?) {
            TypeKind::Ref { inner } | TypeKind::MutRef { inner } => self.resolve_type_aliases(&inner.node),
            _ => return None,
        };
        let TypeKind::Named { name: type_name, type_args } = pointee else {
            return None;
        };
        let field = first_field_name(place)?;
        let substitution: HashMap<String, TypeKind> = self
            .struct_generic_params
            .get(&type_name)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .zip(type_args.into_iter().map(|argument| argument.node))
            .collect();
        let mut found = None;
        for (declared, ty) in self.struct_defs.get(&type_name)? {
            let ty = self.bc_specialized(super::typecheck::substitute_type_kind(ty, &substitution));
            if self.bc_may_hold_borrowed_views(&ty) {
                return None;
            }
            if declared == field {
                found = Some(ty);
            }
        }
        Some((var.binding, found?))
    }

    /// The binding of the reference root of `b.f..` and the loan bit of `f`
    /// when a view read out of `f` borrows only that field through `b`
    /// (`bc_reference_owning_field`).
    fn bc_reference_place_field(&self, place: &Expr, env: &MoveEnv) -> Option<(BindingId, u64)> {
        let (binding, _) = self.bc_reference_owning_field(place, env)?;
        Some((binding, self.bc_root_field(place, env)?))
    }

    /// The loan bit of `root[index]` when `root` is a local fixed array (not
    /// a reference to one) and the index is an integer literal: elements are
    /// disjoint storage. Indexes past 63 share bit 63, which only adds
    /// conflicts.
    /// `root[k]` of a local fixed array with an integer literal index in
    /// bounds (D-048): the root and the element's moved-path `[k]`.
    fn bc_constant_element(&self, object: &Expr, indices: &[Expr], env: &MoveEnv) -> Option<(String, String)> {
        let ExprKind::Ident(root) = &strip_groups(object).node else {
            return None;
        };
        let [index] = indices else { return None };
        let ExprKind::Literal(Literal::Int(index)) = strip_groups(index).node else {
            return None;
        };
        let ty = env.lookup(root)?.ty.as_ref()?;
        let TypeKind::Array { len, .. } = self.resolve_type_aliases(ty) else {
            return None;
        };
        (index < len).then(|| (root.clone(), format!("[{index}]")))
    }

    /// Whether `root[k]` may move out (D-048): as for a field, the array is
    /// a whole, unborrowed (at that element) local of this frame, and its
    /// cleanup mask has a bit for every element.
    fn bc_can_move_element(&self, root: &str, indices: &[Expr], env: &MoveEnv) -> bool {
        let Some(var) = env.lookup(root) else {
            return false;
        };
        let element = self.bc_element_bit(env, root, indices);
        let captured = env
            .capture_boundary
            .is_some_and(|boundary| env.binding_depth(root).is_none_or(|depth| depth < boundary));
        let borrowed = |loan: &Option<Loan>| loan.as_ref().is_some_and(|loan| loan.overlaps(element));
        if var.moved_at.is_some()
            || borrowed(&var.shared_borrow)
            || borrowed(&var.exclusive_borrow)
            || captured
            || env.hook_parts.contains_key(&var.binding)
        {
            return false;
        }
        matches!(
            var.ty.as_ref().map(|ty| self.resolve_type_aliases(ty)),
            Some(TypeKind::Array { len, .. }) if len + 1 < 63
        )
    }

    fn bc_element_bit(&self, env: &MoveEnv, root: &str, indices: &[Expr]) -> Option<u64> {
        let [index] = indices else { return None };
        let ExprKind::Literal(Literal::Int(index)) = strip_groups(index).node else {
            return None;
        };
        let ty = env.lookup(root)?.ty.as_ref()?;
        matches!(self.resolve_type_aliases(ty), TypeKind::Array { .. }).then(|| 1 << index.min(63))
    }

    /// Evaluate the object of `object.field`; when it is a root variable the
    /// access concerns only `field` (field-level loans).
    fn bc_expr_with_field_access(&mut self, object: &Expr, field: &str, env: &mut MoveEnv) {
        let saved = env.field_access;
        env.field_access = match &strip_groups(object).node {
            ExprKind::Ident(root) => Some(self.bc_field_bit(env, root, field)),
            _ => None,
        };
        self.bc_expr(object, env, false);
        env.field_access = saved;
    }

    /// Whether the place of `target` is found after the assigned value ran
    /// (D-052): it is a part of a variable, reached without a call.
    fn bc_finds_place_after_value(&self, target: &Expr) -> bool {
        let builtin_index = |container: &Expr| {
            self.bc_annotated_type(container).is_some_and(|ty| {
                let ty = match self.resolve_type_aliases(&ty) {
                    TypeKind::Ref { inner } | TypeKind::MutRef { inner } => self.resolve_type_aliases(&inner.node),
                    ty => ty,
                };
                matches!(ty, TypeKind::Array { .. } | TypeKind::Slice { .. } | TypeKind::FlexibleArray { .. })
                    || matches!(ty, TypeKind::Named { name, .. } if name == "Array")
            })
        };
        crate::evaluation::finds_place_after_value(target, &builtin_index)
    }

    /// The operands of an assignment target. A place that is found before the
    /// value ran also keeps the storage that holds it; for one found after it,
    /// the value may not rebind the reference that the target goes through
    /// (`r.n = (r = &b!).n`): the write would go to another place than the one
    /// written.
    fn bc_place_observation(&mut self, target: &Expr, value: &Expr, env: &mut MoveEnv) {
        if !self.bc_finds_place_after_value(target) {
            self.bc_observe_place(target, env);
            return;
        }
        // Observing the place would widen a loan its variable already has
        // (`g[0][0] = f()` beside a live `&g[1][1]`), so it runs on a copy;
        // only the index operands count.
        let loaned = projection_root_ident(target)
            .and_then(|name| env.lookup(name))
            .is_some_and(|variable| variable.shared_borrow.is_some() || variable.pending_storage.is_some());
        if loaned {
            let mut observed = env.clone();
            observed.enter_observation_scope();
            self.bc_observe_place(target, &mut observed);
            let reported = self.errors.len();
            for index in place_indices(target) {
                self.bc_expr(index, env, false);
            }
            self.errors.truncate(reported);
        } else {
            env.enter_observation_scope();
            self.bc_observe_place(target, env);
            env.exit_scope();
        }
        self.bc_reject_rebound_place(target, false, &[target, value], env);
    }

    /// The operands `values` run before the place `place` is found, so none of
    /// them may rebind a reference that it goes through (`itself`: or that it
    /// is). A raw pointer was read before them.
    fn bc_reject_rebound_place(&mut self, place: &Expr, itself: bool, values: &[&Expr], env: &MoveEnv) {
        let Some(name) = projection_root_ident(place) else {
            return;
        };
        let mut references = Vec::new();
        let mut current = strip_groups(place);
        let mut passes = itself;
        loop {
            let ty = match &current.node {
                ExprKind::Ident(name) => env.lookup(name).and_then(|variable| variable.ty.clone()),
                _ => self.bc_annotated_type(current),
            };
            if passes
                && ty.is_some_and(|ty| {
                    matches!(self.resolve_type_aliases(&ty), TypeKind::Ref { .. } | TypeKind::MutRef { .. })
                })
            {
                references.push(place_steps(current));
            }
            current = match &current.node {
                ExprKind::Field { object: holder, .. }
                | ExprKind::Index { object: holder, .. }
                | ExprKind::Cast { expr: holder, .. }
                | ExprKind::Unary { op: UnaryOpKind::Deref, expr: holder } => strip_groups(holder),
                _ => break,
            };
            passes = true;
        }
        let rebinding = values.iter().flat_map(|value| assignments_within(value)).find(|assigned| {
            let steps = place_steps(assigned);
            // `*r = value` replaces what `r` refers to, not `r`.
            let referent = matches!(strip_groups(assigned).node, ExprKind::Unary { op: UnaryOpKind::Deref, .. });
            projection_root_ident(assigned) == Some(name)
                && references.iter().any(|reference| {
                    may_hold_place(&steps, reference) && !(referent && steps.len() == reference.len())
                })
        });
        if let Some(rebinding) = rebinding {
            self.push_error(
                rebinding.span,
                "S10",
                if itself {
                    format!("cannot rebind a reference of `{name}` in an argument of a method that writes through `{name}`; rebind it in its own statement")
                } else {
                    format!("cannot rebind a reference of `{name}` in the value that is assigned through `{name}`; rebind it in its own statement")
                },
            );
        }
    }

    /// The value of an assignment may have moved what holds the target
    /// (`w.q.v = eat(w.q)`, batch 20 review: written into freed storage). An
    /// element at a computed index may be any moved one, and then the old value
    /// of `a[i] = eat(a[0])` is gone as well; `reads`: the old value of the
    /// target itself is used (`t += eat(t)`).
    fn bc_reject_write_into_moved(&mut self, target: &Expr, reads: bool, env: &MoveEnv) {
        let Some(name) = projection_root_ident(target) else {
            return;
        };
        let Some(variable) = env.lookup(name) else {
            return;
        };
        let steps = place_steps(target);
        let replaced = !reads && steps.iter().all(|step| step != "[*]");
        let moved = variable.moved_at.map(|at| (name.to_string(), at)).or_else(|| {
            (variable.moved_fields.iter())
                .find(|(path, _)| {
                    let moved: Vec<String> = path.split('.').map(str::to_string).collect();
                    may_hold_place(&moved, &steps) && !(replaced && moved.len() == steps.len())
                })
                .map(|(path, at)| {
                    let part = if path.starts_with('[') { path.clone() } else { format!(".{path}") };
                    (format!("{name}{part}"), *at)
                })
        });
        if let Some((moved, at)) = moved {
            self.push_error(
                target.span,
                "S10",
                format!("cannot assign to a part of `{moved}`: the assigned value moved it (moved at {})", self.loan_label(at)),
            );
        }
    }

    /// The value of an assignment. What it borrows only to compute a value
    /// that holds no borrow is free again when the assignment writes, as after
    /// `const n = f(&w);`.
    fn bc_assigned_value(&mut self, value: &Expr, env: &mut MoveEnv, consumed: bool) {
        let owned = self
            .bc_annotated_type(value)
            .is_some_and(|ty| !self.bc_may_hold_storage_reference(&ty) && !self.bc_may_hold_borrowed_views(&ty));
        if owned {
            env.enter_scope();
        }
        self.bc_expr(value, env, consumed);
        if owned {
            env.exit_scope();
        }
    }

    /// The value of an assignment may have stored a reference to what the
    /// assignment then replaces (`w = keep(&w, &h!)`: `h` read freed text).
    /// A value that itself refers to the target has its own rule; what it
    /// stored elsewhere (`v = V { s: v.s, o: f((n = v.o.as_str())) }`) counts.
    fn bc_reject_write_borrowed_by_value(&mut self, target: &Expr, value: &Expr, projected: bool, env: &mut MoveEnv) {
        if crate::evaluation::leaves_places_alone(value) || (projected && !self.bc_finds_place_after_value(target)) {
            return;
        }
        let binding = projection_root_ident(target).and_then(|name| env.lookup(name)).map(|variable| variable.binding);
        let borrows_target = |origins: &BTreeSet<ViewOrigin>| {
            origins.iter().filter_map(ViewOrigin::storage_root).any(|root| Some(root.binding) == binding)
        };
        let stored_elsewhere = || {
            let (mut sinks, mut arguments) = (Vec::new(), Vec::new());
            let statement = Spanned { node: StmtKind::ExprStmt(value.clone()), span: value.span };
            collect_stmt_sinks(&statement, &mut sinks, &mut arguments, &|_| true);
            (sinks.iter().chain(&arguments))
                .filter_map(|name| env.lookup(name))
                .any(|variable| Some(variable.binding) != binding && borrows_target(&variable.view_origins))
        };
        if !borrows_target(&self.bc_referent_view_origins(value, env)) || stored_elsewhere() {
            self.bc_reject_borrowed_write_through(target, env, projected);
        }
    }

    fn bc_observe_place(&mut self, target: &Expr, env: &mut MoveEnv) {
        self.bc_note_lent_place(target);
        match &target.node {
            ExprKind::Group(inner) => self.bc_observe_place(inner, env),
            ExprKind::Ident(_) => {}
            ExprKind::Field { object, name } => {
                self.bc_expr_with_field_access(object, name, env);
                let saved = env.field_access;
                env.field_access = match &strip_groups(object).node {
                    ExprKind::Ident(root) => Some(self.bc_field_bit(env, root, name)),
                    _ => None,
                };
                self.bc_loan_place(object, env);
                env.field_access = saved;
            }
            ExprKind::Index { object, indices } => {
                let saved = env.field_access;
                env.field_access = match &strip_groups(object).node {
                    ExprKind::Ident(root) => self.bc_element_bit(env, root, indices),
                    _ => None,
                };
                self.bc_expr(object, env, false);
                self.bc_loan_place(object, env);
                env.field_access = saved;
                for index in indices {
                    self.bc_expr(index, env, false);
                }
            }
            ExprKind::Unary {
                op: UnaryOpKind::Deref,
                expr,
            } => {
                self.bc_expr(expr, env, false);
                self.bc_loan_observation(expr, env);
            }
            _ => self.bc_expr(target, env, false),
        }
    }

    /// A returned reference must point into what the caller passed: a
    /// reference parameter rebound to a local (`p = &local; ret p;`) would
    /// dangle (plan item 37).
    fn bc_reject_reference_escape(&mut self, value: &Expr, env: &MoveEnv) {
        // `&str` included: a `&str` parameter could always be rebound.
        let reference = self
            .bc_annotated_type(value)
            .is_some_and(|ty| matches!(self.resolve_type_aliases(&ty), TypeKind::Ref { .. } | TypeKind::MutRef { .. }));
        if !reference {
            return;
        }
        let mut referents = self.bc_referent_view_origins(value, env);
        // A reference read out of a variadic slice (`ret xs[0]`) points to
        // what the caller passed, not into the call's slice buffer.
        if matches!(strip_groups(value).node, ExprKind::Index { .. } | ExprKind::Field { .. }) {
            referents = self.bc_without_frame_buffers(referents, env);
        }
        let escaping: BTreeSet<String> = referents
            .iter()
            .filter_map(|origin| match origin {
                ViewOrigin::Parameter { .. } => None,
                other => Some(other.storage_root().map_or_else(|| "a local".to_string(), |root| format!("`{}`", root.name))),
            })
            .collect();
        if !escaping.is_empty() {
            self.push_error(
                value.span,
                "S10",
                format!(
                    "cannot return a reference to {}: it does not outlive this function",
                    escaping.into_iter().collect::<Vec<_>>().join(", ")
                ),
            );
        }
    }

    fn bc_reject_view_escape(&mut self, value: &Expr, env: &MoveEnv, destination: &str) {
        self.bc_reject_origin_escape(value, &BTreeSet::new(), env, destination);
    }

    /// `bc_reject_view_escape`, with the origins of the reference `value`
    /// (`bc_referent_view_origins`): a plain reference to a temporary holds
    /// no view that would name it (`a.r = mk().me()`, plan C20jt).
    fn bc_reject_origin_escape(
        &mut self,
        value: &Expr,
        referents: &BTreeSet<ViewOrigin>,
        env: &MoveEnv,
        destination: &str,
    ) {
        // Parameter slots remain symbolic in source helpers. Their callers
        // instantiate retained slots with actual roots and extend lexical loans.
        // Local/temporary/unverified roots cannot escape through this boundary.
        // This is conservative result flow, not a D-014 escape certificate.
        let escaping: Vec<String> = self
            .bc_view_origins(value, env)
            .iter()
            .chain(referents.iter().filter(|origin| matches!(origin, ViewOrigin::Temporary | ViewOrigin::UnverifiedCall)))
            .filter_map(|origin| match origin {
                ViewOrigin::Parameter { .. } => None,
                ViewOrigin::Temporary => Some("a temporary".to_string()),
                ViewOrigin::UnverifiedCall => Some("a call result without result-retention facts".to_string()),
                other => Some(other.storage_root().map_or_else(|| "a local".to_string(), |root| format!("`{}`", root.name))),
            })
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if !escaping.is_empty() {
            self.push_error(value.span, "S10", format!(
                "cannot {destination} a borrowed value (string view, reference or closure capturing one): it borrows {}, which does not outlive this function",
                escaping.join(", ")));
        }
    }

    /// A closure's result may borrow what outlives every call of it: what
    /// its reference parameters and captured views and references borrow,
    /// and the enclosing function's reference parameters (plan item 48).
    /// Its by-value parameters, its environment and temporaries do not.
    fn bc_reject_closure_result_escape(&mut self, body: &Expr, env: &MoveEnv) {
        let boundary = env.capture_boundary.unwrap_or(0);
        let mut origins = self.bc_view_origins(body, env);
        // A returned reference also carries its referent (`|n| &n` points
        // into the call's own parameter).
        if self
            .bc_annotated_type(body)
            .is_some_and(|ty| matches!(self.resolve_type_aliases(&ty), TypeKind::Ref { .. } | TypeKind::MutRef { .. }))
        {
            origins.extend(self.bc_referent_view_origins(body, env));
        }
        // Inside the closure only its parameters (and match bindings) are
        // declared: a borrowed one (`&T`, `str`, a slice) points to what the
        // caller passed; a by-value one dies with the call.
        let borrowed_parameter = |name: &str| {
            env.lookup(name).and_then(|var| var.ty.as_ref()).is_some_and(|ty| {
                matches!(
                    self.resolve_type_aliases(ty),
                    TypeKind::Ref { .. } | TypeKind::MutRef { .. } | TypeKind::Str | TypeKind::Slice { .. }
                )
            })
        };
        // A captured variable lives in the closure's environment (copied or
        // moved there): a result pointing into it would make every call's
        // result borrow the closure value, which `fn` types cannot express
        // (`apply(f, &x)` returns `f(x)`). What captured views and
        // references borrow lies outside and outlives the closure.
        let mut captured = Vec::new();
        super::typecheck::collect_expr_identifiers(body, &mut captured);
        let escaping: Vec<String> = origins
            .iter()
            .filter_map(|origin| match origin {
                ViewOrigin::Parameter { .. } => None,
                ViewOrigin::Temporary => Some("a temporary".to_string()),
                ViewOrigin::UnverifiedCall => Some("a call result without result-retention facts".to_string()),
                other => match other.storage_root() {
                    Some(root) if root.scope_depth < boundary && captured.contains(&root.name) => {
                        Some(format!("the closure's own capture `{}`", root.name))
                    }
                    Some(root) if root.scope_depth < boundary => None,
                    Some(root) if borrowed_parameter(&root.name) => None,
                    Some(root) => Some(format!("`{}`", root.name)),
                    None => Some("a local".to_string()),
                },
            })
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if !escaping.is_empty() {
            self.push_error(body.span, "S10", format!(
                "cannot return from a closure a borrowed value (string view, reference or closure capturing one): it borrows {}, which does not outlive the call",
                escaping.join(", ")));
            return;
        }
        // A reference parameter's own slot dies with the call: a result that
        // can hold `&&T` must not take its address (`|r| &r`, `|r| Some(&r)`;
        // plan C20ah). Inside the closure its parameters are the innermost
        // declarations.
        if self.bc_annotated_type(body).is_some_and(|ty| self.bc_may_hold_reference_slot(&ty)) {
            let mut slots = Vec::new();
            collect_slot_borrows(body, &mut slots);
            let parameters: Vec<(String, Span)> = slots
                .into_iter()
                .filter(|(name, _)| {
                    env.binding_depth(name).is_some_and(|depth| depth >= boundary) && borrowed_parameter(name)
                })
                .collect();
            for (name, at) in parameters {
                self.push_error(at, "S10", format!(
                    "cannot return from a closure the address of its reference parameter `{name}`: the parameter does not outlive the call; return `{name}` itself"));
            }
        }
    }

    fn bc_stmt(&mut self, stmt: &Stmt, env: &mut MoveEnv) {
        for expr in stmt_expressions(stmt) {
            self.bc_reject_assignment_of_read_reference(expr, env);
        }
        match &stmt.node {
            StmtKind::Var {
                name, ty, value, ..
            } => {
                let var_ty = ty.as_ref().map(|t| self.bc_specialized(t.node.clone())).or_else(|| {
                    value
                        .as_ref()
                        .and_then(|value| self.bc_annotated_type(value))
                });
                let reborrow = value
                    .as_ref()
                    .is_some_and(|value| self.bc_is_reborrow_binding(var_ty.as_ref(), value));
                if let Some(v) = value {
                    self.bc_expr(v, env, !reborrow);
                }
                let origins = value
                    .as_ref()
                    .map(|value| self.bc_declared_binding_origins(var_ty.as_ref(), value, env));
                if let Some(var_ty) = &var_ty {
                    self.bc_record_destructor_root(var_ty);
                }
                env.declare(name.clone(), var_ty, stmt.span, 0);
                if let Some(value) = value {
                    self.bc_bind_view_origins(
                        name,
                        value,
                        origins.expect("initialized binding"),
                        env,
                    );
                    if reborrow {
                        self.bc_freeze_reborrowed_capability(name, value, env);
                    }
                }
            }
            StmtKind::Const {
                name, ty, value, ..
            } => {
                let var_ty = ty
                    .as_ref()
                    .map(|t| self.bc_specialized(t.node.clone()))
                    .or_else(|| self.bc_annotated_type(value));
                let reborrow = self.bc_is_reborrow_binding(var_ty.as_ref(), value);
                self.bc_expr(value, env, !reborrow);
                let origins = self.bc_declared_binding_origins(var_ty.as_ref(), value, env);
                if let Some(var_ty) = &var_ty {
                    self.bc_record_destructor_root(var_ty);
                }
                env.declare(name.clone(), var_ty, stmt.span, 0);
                self.bc_bind_view_origins(name, value, origins, env);
                if reborrow {
                    self.bc_freeze_reborrowed_capability(name, value, env);
                }
            }
            StmtKind::Return(Some(expr)) => {
                // The narrow structural field-transfer rule moves ownership of
                // this field; its storage is not a borrowed return projection.
                let transfers_field = self.bc_can_return_receiver_field(expr, env);
                // A field whose type cannot hold a borrowed view (an owned
                // `String`, scalars, aggregates of them) moves or copies out
                // with what it owns: it borrows nothing from its root
                // (`ret o.name`, plan C34), as `const s = o.name; ret s;`.
                let owned_field = matches!(strip_groups(expr).node, ExprKind::Field { .. })
                    && self
                        .bc_annotated_type(expr)
                        .is_some_and(|ty| !self.bc_may_hold_borrowed_views(&ty));
                if !transfers_field && !owned_field {
                    self.bc_reject_view_escape(expr, env, "return");
                }
                if !transfers_field {
                    self.bc_reject_reference_escape(expr, env);
                }
                let captured = self.bc_exclusive_roots(&[expr], env);
                self.bc_note_exclusive_captures(&captured, env);
                // Return exits the function; moves here don't affect post-return code.
                // Use a cloned env with loop_depth=0 to suppress the "move in loop" error
                // (the loop never runs again after a return) and don't apply back.
                let mut ret_env = env.clone();
                ret_env.loop_depth = 0;
                if transfers_field {
                    ret_env.returning_receiver_field = ret_env.consuming_receiver.clone();
                }
                self.bc_expr(expr, &mut ret_env, true);
            }
            StmtKind::Return(None) => {}
            StmtKind::ExprStmt(expr) => {
                // A discarded `match` result is destroyed at the statement:
                // an arm yielding an outer owner moves it (as in codegen).
                let discarded = matches!(expr.node, ExprKind::Match { .. }).then_some((expr.span.start, expr.span.end));
                let previous = std::mem::replace(&mut self.discarded_match_span, discarded);
                self.bc_expr(expr, env, discarded.is_some());
                self.discarded_match_span = previous;
            }
            StmtKind::If {
                condition,
                then_block,
                else_if,
                else_block,
            } => {
                let live_after_if = self
                    .bc_stmt_liveness
                    .last()
                    .map(|(_, live)| live.clone())
                    .unwrap_or_default();
                let before_cond = env.loan_snapshot();
                self.bc_expr(condition, env, false);
                // Record any holders that acquired loans during `condition`
                // (e.g. `if save(&keep!, v)`) before releasing holders that
                // are dead in a branch (plan C20di).
                let mut all_after_cond = live_after_if.clone();
                for s in &then_block.stmts {
                    let mut names = Vec::new();
                    collect_stmt_identifiers(s, &mut names);
                    all_after_cond.extend(names);
                }
                for (c, b) in else_if {
                    let mut names = Vec::new();
                    super::typecheck::collect_expr_identifiers(c, &mut names);
                    all_after_cond.extend(names);
                    for s in &b.stmts {
                        let mut bnames = Vec::new();
                        collect_stmt_identifiers(s, &mut bnames);
                        all_after_cond.extend(bnames);
                    }
                }
                if let Some(eb) = else_block {
                    for s in &eb.stmts {
                        let mut names = Vec::new();
                        collect_stmt_identifiers(s, &mut names);
                        all_after_cond.extend(names);
                    }
                }
                let cond_stmt = Spanned {
                    node: StmtKind::ExprStmt(condition.clone()),
                    span: condition.span,
                };
                let depth = env.scopes.len() - 1;
                self.bc_track_loan_holders(&cond_stmt, &all_after_cond, &all_after_cond, &before_cond, depth, env);

                let (then_live, _) = Self::bc_block_live_after(&then_block.stmts, &live_after_if);
                let mut then_env = env.clone();
                then_env.release_dead_holders(&then_live);
                self.bc_block(then_block, &mut then_env);
                let in_loop = env.loop_depth > 0;
                let mut all_envs =
                    vec![(then_env, self.bc_block_leaves_branch(then_block, in_loop))];
                // Later conditions are evaluated on the fall-through path of
                // the earlier ones, so their own moves carry forward.
                // They run only when earlier conditions fail, so they are
                // conditional code themselves.
                let mut condition_env = env.clone();
                for (else_if_cond, else_if_block) in else_if {
                    let before_ei = condition_env.loan_snapshot();
                    self.bc_reject_assignment_of_read_reference(else_if_cond, &condition_env);
                    self.bc_expr(else_if_cond, &mut condition_env, false);
                    let ei_cond_stmt = Spanned {
                        node: StmtKind::ExprStmt(else_if_cond.clone()),
                        span: else_if_cond.span,
                    };
                    self.bc_track_loan_holders(&ei_cond_stmt, &all_after_cond, &all_after_cond, &before_ei, depth, &mut condition_env);
                    let (ei_live, _) = Self::bc_block_live_after(&else_if_block.stmts, &live_after_if);
                    let mut ei_env = condition_env.clone();
                    ei_env.release_dead_holders(&ei_live);
                    self.bc_block(else_if_block, &mut ei_env);
                    all_envs.push((ei_env, self.bc_block_leaves_branch(else_if_block, in_loop)));
                }
                env.apply_branch_moves(&condition_env);
                if let Some(eb) = else_block {
                    let (else_live, _) = Self::bc_block_live_after(&eb.stmts, &live_after_if);
                    let mut else_env = condition_env.clone();
                    else_env.release_dead_holders(&else_live);
                    self.bc_block(eb, &mut else_env);
                    all_envs.push((else_env, self.bc_block_leaves_branch(eb, in_loop)));
                }
                // Moved in any branch that can fall through → moved after. A
                // branch that leaves the function (or, in a loop, the iteration
                // through `continue`/`break`) never reaches later code here.
                for (branch_env, exits) in &all_envs {
                    if !exits {
                        env.apply_branch_moves(branch_env);
                    }
                }
                // With an `else`, every path runs a branch: an owner moved
                // before the `if` that each continuing branch assigned again
                // is valid after it (D-038 item 9).
                if else_block.is_some() {
                    let continuing: Vec<&MoveEnv> =
                        all_envs.iter().filter(|(_, exits)| !exits).map(|(branch, _)| branch).collect();
                    env.reinit_where_all(&continuing);
                    env.release_where_all(&continuing);
                }
            }
            StmtKind::For { kind, body } => {
                // Evaluate range bounds BEFORE entering the loop scope so
                // any moves happen at the outer loop depth.
                if let ForLoop::Each {
                    iter: ForIter::Range { start, end, .. },
                    ..
                } = kind
                {
                    self.bc_expr(start, env, false);
                    self.bc_expr(end, env, false);
                }
                let mut loop_env = env.clone();
                loop_env.enter_scope();
                let mut iterator_mutates = false;
                if let ForLoop::Each {
                    iter: ForIter::Iter(iterable),
                    ..
                } = kind
                {
                    let iterable_ty = self
                        .bc_annotated_type(iterable)
                        .map(|ty| self.resolve_type_aliases(&ty));
                    let inner_ty = iterable_ty.as_ref().map(|ty| match ty {
                        TypeKind::Ref { inner } | TypeKind::MutRef { inner } => {
                            self.resolve_type_aliases(&inner.node)
                        }
                        other => other.clone(),
                    });
                    // Only items that may view the iterator can be invalidated
                    // by advancing it (review: `Words { src: str }` reached
                    // through `get(&h!)` or `&h.it!` was rejected).
                    iterator_mutates = inner_ty
                        .as_ref()
                        .is_some_and(|ty| self.bc_iterator_mutates(ty) && self.bc_iterator_items_may_view_iterator(ty));
                    // Evaluate the iterable in `loop_env` (still at outer
                    // `loop_depth`), so temporary borrows (`&c!`, `get(&h!)`)
                    // stay scoped to the loop while by-value moves (`for x : c`)
                    // propagate back into `env`.
                    if matches!(iterable_ty, Some(TypeKind::MutRef { .. })) {
                        if self.bc_is_exclusive_capability(iterable)
                            && let ExprKind::Ident(name) = &projection_base(iterable).node
                        {
                            let name = name.clone();
                            let field = self.bc_root_field(iterable, &loop_env);
                            if let Some(loan) = loop_env
                                .lookup(&name)
                                .and_then(|variable| {
                                    variable.shared_borrow.or(variable.exclusive_borrow)
                                })
                                .filter(|loan| loan.overlaps(field))
                            {
                                self.push_error(
                                    iterable.span,
                                    "S10",
                                    format!(
                                        "cannot use `{name}` as an exclusive reference while it is borrowed (borrowed at {})",
                                        self.loan_label(loan.at)
                                    ),
                                );
                            } else if iterator_mutates {
                                self.bc_check_exclusive_referents(&name, iterable.span, &loop_env);
                            }
                            self.bc_expr(iterable, &mut loop_env, false);
                            loop_env.mark_reference_borrowed(
                                &name,
                                iterable.span,
                                iterator_mutates,
                                field,
                            );
                        } else {
                            self.bc_expr(iterable, &mut loop_env, false);
                        }
                    } else if matches!(iterable_ty, Some(TypeKind::Ref { .. })) {
                        self.bc_expr(iterable, &mut loop_env, false);
                    } else {
                        // `for x : iterable` moves the iterable (like Rust's
                        // `for x in collection`). Borrow with `for x : &collection`.
                        self.bc_expr(iterable, &mut loop_env, true);
                    }
                    // A temporary iterable carrying exclusive capabilities
                    // (`for r : [arr_of(&w!)]`, `for x : get(&h!)`) keeps their
                    // roots exclusively borrowed through the loop. Do not add a
                    // spurious shared borrow on those same exclusive roots, or
                    // an outer holder's shared borrow will look unchanged at
                    // the back edge.
                    if !is_place_expr(iterable) {
                        // The temporaries of the iterable are destroyed before
                        // the first iteration.
                        if self.bc_borrowed_argument_origins(iterable, &loop_env).contains(&ViewOrigin::Temporary) {
                            self.push_error(
                                iterable.span,
                                "S10",
                                "cannot iterate over views of a temporary owner; keep the owner in a local binding".to_string(),
                            );
                        }
                        let depth = loop_env.scopes.len() - 1;
                        let exclusive_roots = self.bc_exclusive_roots(&[iterable], &loop_env);
                        for root in &exclusive_roots {
                            loop_env.extend_holder_loan(root, true, iterable.span, depth);
                        }
                        // Views and references the temporary holds keep their
                        // owners shared-borrowed through the loop (plan C20b:
                        // `for k : [s.as_str()] { s.push_str(..) }` read freed
                        // storage).
                        for origin in self.bc_borrowed_argument_origins(iterable, &loop_env) {
                            if let ViewOrigin::Owner(root) = origin
                                && !exclusive_roots.iter().any(|exclusive| {
                                    exclusive.binding == root.binding
                                        && (exclusive.field.is_none()
                                            || exclusive.field == root.field)
                                })
                            {
                                loop_env.extend_holder_loan(&root, false, iterable.span, depth);
                            }
                        }
                    }
                    // The loop calls `has_next` and `next`, which may store
                    // what the iterator holds through a reference that it
                    // holds (batch 25 review).
                    if let Some(iterator) = &inner_ty
                        && self.iterator_item_type(iterator).is_some()
                        && ["has_next", "next"].iter().any(|method| {
                            let TypeKind::Named { name, .. } = iterator else {
                                return true;
                            };
                            let callee = format!("{name}.{method}");
                            let exact = self
                                .ownership_signature_index
                                .get(&callee)
                                .is_some_and(|summary| summary.direct_call_eligible && !summary.generic_template);
                            !exact || self.param_view_stores.get(&callee).is_some_and(|stores| stores.contains(&(0, 0)))
                        })
                    {
                        self.bc_apply_holder_store(iterable, None, &mut loop_env);
                    }
                    // A local iterated by value is owned by the loop until it
                    // ends: assigning it in the body would free the storage the
                    // loop still reads (plan C20c: `for r : v { v = Array.new(); }`).
                    // A `Copy` iterable (a fixed array of `Copy` values, D-045) is
                    // iterated as a snapshot: the local stays assignable.
                    if let ExprKind::Ident(name) = &strip_groups(iterable).node
                        && !matches!(iterable_ty, Some(TypeKind::Ref { .. } | TypeKind::MutRef { .. }))
                        && env
                            .lookup(name)
                            .and_then(|variable| variable.ty.as_ref())
                            .is_some_and(|ty| self.bc_is_move_type(ty))
                        && let Some(root) = env.owner_root(name)
                    {
                        let depth = loop_env.scopes.len() - 1;
                        loop_env.extend_holder_loan(&root, true, iterable.span, depth);
                    }
                    // The loop reads the iterable until it ends, whatever the
                    // body gives to the variables named in it
                    // (`for x : [r, r] { r = &z; .. }`).
                    // A fixed array of plain values is walked in a copy.
                    let copied = self.bc_annotated_type(iterable).is_some_and(|ty| {
                        matches!(self.resolve_type_aliases(&ty), TypeKind::Array { .. }) && !self.bc_may_hold_borrow(&ty)
                    });
                    if !copied {
                        let mut held = self.bc_borrowed_argument_origins(iterable, &loop_env);
                        held.extend(self.bc_view_origins(iterable, &loop_env));
                        loop_env.hold_through_loop(BindingId::loop_iterable(iterable.span), &held);
                    }
                }
                // Initialization runs once; its owners persist across iterations.
                if let ForLoop::CStyle {
                    init: Some(init), ..
                } = kind
                {
                    let before = loop_env.loan_snapshot();
                    self.bc_stmt(init, &mut loop_env);
                    self.bc_track_loop_header(init, &before, &mut loop_env);
                }
                loop_env.loop_depth += 1;
                env.forget_field_origins();
                loop_env.forget_field_origins();
                let outer = env.clone();
                let at_entry = loop_env.loan_depth_snapshot();
                let entry_moved: BTreeSet<(BindingId, String)> =
                    loop_env.moved_loop_outer_owners().into_iter().map(|(binding, name, _)| (binding, name)).collect();
                self.bc_loop_exits.push(LoopExits { entry_moved: entry_moved.clone(), ..Default::default() });
                let outer_after_for = self
                    .bc_stmt_liveness
                    .last()
                    .map(|(_, live)| live.clone())
                    .unwrap_or_default();
                // What the next pass reads, unless the header gives it another
                // value first.
                let (mut loop_live_out, _) = Self::bc_block_live_after(&body.stmts, &outer_after_for);
                match kind {
                    ForLoop::CStyle { condition, update, .. } => {
                        for part in condition.iter().chain(update) {
                            live_before(part, &mut loop_live_out);
                        }
                    }
                    ForLoop::Each { iter, .. } => match iter {
                        ForIter::Range { start, end, .. } => {
                            let mut names = Vec::new();
                            super::typecheck::collect_expr_identifiers(start, &mut names);
                            super::typecheck::collect_expr_identifiers(end, &mut names);
                            loop_live_out.extend(names);
                        }
                        ForIter::Iter(iterable) => {
                            let mut names = Vec::new();
                            super::typecheck::collect_expr_identifiers(iterable, &mut names);
                            loop_live_out.extend(names);
                        }
                    },
                    ForLoop::Cond { condition } => {
                        if let Some(c) = condition {
                            live_before(c, &mut loop_live_out);
                        }
                    }
                }
                loop_live_out.extend(outer_after_for.iter().cloned());
                self.bc_stmt_liveness.push((None, loop_live_out));
                let reachable = self.bc_loop_iteration(stmt, kind, body, &outer, &mut loop_env);
                let mut exits = self.bc_loop_exits.pop().unwrap_or_default();
                // Advancing a mutating iterator (`has_next`/`next` with `&Self!`)
                // on the back edge writes its referent: any borrowed item saved
                // into an outer binding or container that survives to the next
                // iteration conflicts with that write.
                if reachable
                    && iterator_mutates
                    && let ForLoop::Each {
                        iter: ForIter::Iter(iterable),
                        ..
                    } = kind
                {
                    self.bc_check_iterator_back_edge_advance(iterable, &outer, &loop_env);
                }
                self.bc_check_back_edge(stmt, kind, body, &outer, &loop_env, reachable, &mut exits);
                // A loan created in the body that outlives the iteration is
                // live on the back edge: check the body once more under it,
                // keeping only the borrow conflicts this second pass finds.
                // Only a reassignable view (`str`, an aggregate holding views
                // or references, D-037, or a rebound reference, plan item 37)
                // declared outside the loop can carry a loan into the next
                // iteration: owned values hold no views.
                let mut body_names = Vec::new();
                for s in &body.stmts {
                    collect_stmt_identifiers(s, &mut body_names);
                }
                let outer_view = body_names.iter().any(|name| {
                    outer.lookup(name).is_some_and(|var| {
                        var.ty.as_ref().is_some_and(|ty| {
                            let ty = self.resolve_type_aliases(ty);
                            self.bc_is_view_value(&ty) || matches!(ty, TypeKind::Ref { .. } | TypeKind::MutRef { .. })
                        })
                    })
                });
                // An outer binding that points into the body's own locals at
                // the back edge (`r = &t` with `t` declared in the body)
                // dangles on the next iteration: those locals are dead there,
                // even when the body declares them again (plan item 37,
                // audit 2026-12-07).
                let loop_depth = env.scopes.len();
                let dangling = loop_env.kill_body_origins(loop_depth);
                let outer_origins = |state: &MoveEnv| -> BTreeSet<(BindingId, ViewOrigin)> {
                    state
                        .scopes
                        .iter()
                        .take(loop_depth)
                        .flat_map(|scope| scope.values())
                        .flat_map(|var| var.view_origins.iter().map(move |origin| (var.binding, origin.clone())))
                        .collect()
                };
                // Also when an outer binding came to refer to something new
                // without a fresh loan (`v = w` copying a view that existed
                // before the loop; review of the fixed point).
                let carried = (outer_view
                    && loop_env
                        .loan_depth_snapshot()
                        .into_iter()
                        .any(|(key, value)| at_entry.get(&key) != Some(&value)))
                    || dangling
                    || !outer_origins(&loop_env).is_subset(&outer_origins(&outer));
                // Later passes run until what the outer bindings may refer to
                // stops growing: a view saved into an outer holder from a
                // value rebound later in the body (`out.push(v); v =
                // y.as_str();`) reaches the holder only on the next pass (C18
                // re-audit 2026-12-22, use after free).
                let mut later_states: Vec<MoveEnv> = Vec::new();
                if carried {
                    let mut known: BTreeSet<(usize, usize, String)> = self
                        .errors
                        .iter()
                        .map(|error| (error.span.start, error.span.end, error.message.clone()))
                        .collect();
                    let mut seen = outer_origins(&loop_env);
                    let mut state = loop_env.clone();
                    let mut converged = false;
                    for _ in 0..16 {
                        let first_new = self.errors.len();
                        let mut next = state.clone();
                        self.bc_loop_exits.push(LoopExits { entry_moved: entry_moved.clone(), ..Default::default() });
                        self.bc_loop_iteration(stmt, kind, body, &outer, &mut next);
                        if let Some(pass) = self.bc_loop_exits.pop() {
                            exits.breaks.extend(pass.breaks);
                            exits.break_states.extend(pass.break_states);
                        }
                        let found: Vec<_> = self.errors.drain(first_new..).collect();
                        for error in found {
                            let conflict = error.message.contains("borrowed")
                                || error.message.contains("string view")
                                || error.message.contains("unavailable owner")
                                || error.message.contains("outlive")
                                || error.message.ends_with("itself")
                                || error.message.contains(READ_BEFORE_ASSIGNMENT);
                            let key = (error.span.start, error.span.end, error.message.clone());
                            if conflict && known.insert(key) {
                                self.errors.push(error);
                            }
                        }
                        next.kill_body_origins(loop_depth);
                        let origins = outer_origins(&next);
                        let grown = !origins.is_subset(&seen);
                        seen.extend(origins);
                        later_states.push(next.clone());
                        if !grown {
                            converged = true;
                            break;
                        }
                        state = next;
                    }
                    if !converged {
                        self.push_error(
                            stmt.span,
                            "S14",
                            "loop borrow analysis did not converge in 16 passes; simplify what the loop saves into outer bindings".to_string(),
                        );
                    }
                }
                loop_env.exit_scope();
                env.apply_branch_moves(&loop_env);
                env.join_exit_borrows(&loop_env);
                // What the later passes saved into outer bindings is live
                // after the loop too.
                for mut later in later_states {
                    later.exit_scope();
                    env.join_exit_borrows(&later);
                }
                // A `break` path leaves the loop with its owners moved, and
                // with what its outer references and holders borrow there.
                for (binding, name, at) in exits.breaks {
                    env.mark_moved_binding(binding, &name, at);
                }
                for state in &exits.break_states {
                    env.join_exit_borrows(state);
                }
                if let ForLoop::Each { iter: ForIter::Iter(iterable), .. } = kind {
                    env.forget_holder(BindingId::loop_iterable(iterable.span));
                }
                self.bc_stmt_liveness.pop();
            }
            StmtKind::Break => {
                self.bc_record_loop_exit(env);
                if let Some(exits) = self.bc_loop_exits.last_mut() {
                    exits.break_states.push(env.clone());
                }
            }
            StmtKind::Continue => {
                if let Some(exits) = self.bc_loop_exits.last_mut() {
                    exits.continues.push(env.clone());
                }
            }
            StmtKind::UnsafeBlock { body } => {
                self.bc_block(body, env);
            }
            StmtKind::CfgBlock { body, .. } => {
                self.bc_block(body, env);
            }
        }
    }

    /// Check an expression for ownership violations.
    ///
    /// `consumed = true` means this expression is in move position (its value is
    /// taken by the surrounding construct). For non-Copy idents, this triggers a
    /// move and checks for move-in-loop and use-after-move.
    /// Returns true only for Named types that are concrete user-defined structs/enums.
    /// Generic type params (K, V, T, etc.) and unknown names are treated as Copy.
    pub(super) fn bc_is_move_type(&self, ty: &TypeKind) -> bool {
        let resolved = self.resolve_type_aliases(ty);
        match &resolved {
            // Primitives and shared references are Copy. Exclusive references are
            // affine capabilities, so assigning one transfers it instead.
            // `void` holds nothing to move (plan C20ea).
            TypeKind::Void
            | TypeKind::Bool
            | TypeKind::Int8
            | TypeKind::Int16
            | TypeKind::Int32
            | TypeKind::Int64
            | TypeKind::Uint8
            | TypeKind::Uint16
            | TypeKind::Uint32
            | TypeKind::Uint64
            | TypeKind::Isize
            | TypeKind::Usize
            | TypeKind::Float16
            | TypeKind::Float32
            | TypeKind::Float64
            | TypeKind::Str
            | TypeKind::Bytes
            | TypeKind::RawPtr { .. }
            | TypeKind::CFn { .. }
            | TypeKind::Ref { .. } => false,
            // A `[T]` slice is a shared, read-only view (like `str`):
            // copying it copies the address and length, and the copy keeps
            // the same origins (D-046).
            TypeKind::Slice { .. } => false,
            TypeKind::Named { name, type_args } if type_args.is_empty() => {
                // A generic parameter moves unless it is bounded by `Copy`
                // (maintainer answer В23А): a template cannot know that an
                // owned argument is safe to duplicate.
                if self.current_generic_params.iter().any(|scope| scope.contains(name)) {
                    return !self.is_copy_type(&resolved);
                }
                self.is_declared_type_name(name)
                    && (self.struct_defs.contains_key(name) || self.enums.contains_key(name))
                    && !self.trait_impls.get(name).is_some_and(|traits| traits.contains("Copy"))
            }
            TypeKind::Named { .. } => !self.is_copy_type(&resolved),
            // D-045: a fixed array of `Copy` elements is `Copy`.
            TypeKind::Array { .. } => !self.is_copy_type(&resolved),
            // All other types (dyn Trait, etc.) are move types.
            _ => true,
        }
    }

    /// Resolve a span to a human-readable `file:line:col` label using source_files.
    /// Where a conflicting loan was taken, with a rebuild hint when it was
    /// kept only because a QZI dependency has no ownership certificate.
    fn loan_label(&self, span: Span) -> String {
        let label = self.span_label(span);
        match self.uncertified_loans.get(&(span.start, span.end)) {
            Some(callee) => format!(
                "{label}; the loan lasts past the call because `{callee}` comes from a QZI artifact \
                 without an ownership certificate: rebuild that dependency with this compiler"
            ),
            None => label,
        }
    }

    /// D-031: a call into a QZI function whose artifact carries no ownership
    /// certificate keeps its reference arguments borrowed; remember them for
    /// `loan_label`.
    fn bc_note_uncertified_call(&mut self, call: &Expr, arguments: &[&Expr]) {
        let Some(callee) = self.bc_resolved_call_name(call).map(str::to_string) else {
            return;
        };
        let uncertified = !self.source_function_symbols.contains(&callee)
            && self
                .certified_effects
                .get(&callee)
                .is_some_and(|record| *record == crate::bytecode::QziOwnershipRecord::unverified(usize::from(record.param_count)));
        if !uncertified {
            return;
        }
        for argument in arguments {
            if matches!(argument.node, ExprKind::Unary { op: UnaryOpKind::Ref | UnaryOpKind::RefMut, .. }) {
                self.uncertified_loans
                    .insert((argument.span.start, argument.span.end), callee.clone());
            }
        }
    }

    fn span_label(&self, span: Span) -> String {
        self.source_files
            .iter()
            .find(|f| f.contains(span))
            .map(|f| f.label(span))
            .unwrap_or_else(|| format!("{}:{}", span.line, span.col))
    }

    fn bc_expr(&mut self, expr: &Expr, env: &mut MoveEnv, consumed: bool) {
        if let Some(frame) = self.bc_release_points.last()
            && let Some(point) = frame.points.get(&(expr.span.start, expr.span.end))
        {
            env.end_dead_loans(frame.depth, point, &frame.later);
        }
        // What is read out of a call's result (`first(&a)?.n`, `a.get_ref(0).cp()`)
        // and holds no borrow ends the loans that result needed. A place that
        // is lent keeps them.
        if !self.bc_lent_places.contains(&(expr.span.start, expr.span.end)) && self.bc_reads_owned_value(expr, env) {
            env.enter_scope();
            self.bc_expr_node(expr, env, consumed);
            env.exit_scope();
        } else {
            self.bc_expr_node(expr, env, consumed);
        }
        // A call result is a temporary that cleanup may destroy (discarded,
        // matched or moved into a binding): its destructor is a root like a
        // local's, so a generic owner's specialized hook is compiled
        // (`mkb(4);` with `mkb() Box[D]` leaked: plan C20bl).
        if matches!(expr.node, ExprKind::Call { .. } | ExprKind::MethodCall { .. })
            && let Some(ty) = self.bc_annotated_type(expr)
            && matches!(self.resolve_type_aliases(&ty), TypeKind::Named { .. } | TypeKind::Array { .. })
        {
            self.bc_record_destructor_root(&ty);
        }
        if (matches!(expr.node, ExprKind::Call { .. } | ExprKind::MethodCall { .. })
            || self.bc_is_user_index(expr))
            && self.bc_annotated_type(expr).is_some_and(|ty| {
                matches!(self.resolve_type_aliases(&ty), TypeKind::Ref { inner }
                    if !matches!(inner.node, TypeKind::Str))
            })
        {
            self.bc_loan_reference_result(expr, env);
        }
        // `first(&a)?` keeps what the reference it yields refers to, like
        // `.unwrap()` (batch 20 review: `const y = first(&a)?;` left `a`
        // unborrowed).
        if matches!(expr.node, ExprKind::Try { .. })
            && let Some(ty) = self.bc_annotated_type(expr)
        {
            match self.resolve_type_aliases(&ty) {
                TypeKind::Ref { inner } if !matches!(inner.node, TypeKind::Str) => {
                    self.bc_loan_held_references(expr, false, expr.span, env);
                }
                // An exclusive one hands its capability to the binding that
                // takes it, as `.unwrap()` does.
                _ => {}
            }
        }
    }

    /// Record that `place` is used where it is, not copied out: so are the
    /// places it is a part of, and the arms it is chosen from.
    fn bc_note_lent_place(&mut self, place: &Expr) {
        // The value that a call returns is a temporary, no place in what its
        // operands borrow (`a.get_ref(0).pt().add(grow(&a!))`).
        if matches!(place.node, ExprKind::Call { .. } | ExprKind::MethodCall { .. }) {
            return;
        }
        self.bc_lent_places.insert((place.span.start, place.span.end));
        match &place.node {
            ExprKind::Group(inner)
            | ExprKind::Field { object: inner, .. }
            | ExprKind::Index { object: inner, .. }
            | ExprKind::Cast { expr: inner, .. }
            | ExprKind::Unary { op: UnaryOpKind::Deref, expr: inner } => self.bc_note_lent_place(inner),
            ExprKind::Match { arms, .. } => {
                for arm in arms {
                    self.bc_note_lent_place(&arm.expr);
                }
            }
            _ => {}
        }
    }

    /// Whether `expr` takes a value that holds no borrow out of the result of
    /// a call: a field, an element, the referent, or what a method with fully
    /// described effects returns.
    fn bc_reads_owned_value(&self, expr: &Expr, env: &MoveEnv) -> bool {
        let read = match &expr.node {
            ExprKind::Field { object, .. } | ExprKind::Index { object, .. } => object,
            ExprKind::Unary { op: UnaryOpKind::Deref, expr: reference } => reference,
            ExprKind::MethodCall { object, .. }
                if !self.bc_is_dynamic_receiver(object)
                    && (self.bc_resolved_direct_call(expr) || self.bc_call_has_nowhere_to_keep(expr, env)) =>
            {
                object
            }
            _ => return false,
        };
        matches!(
            projection_base(read).node,
            ExprKind::Call { .. } | ExprKind::MethodCall { .. } | ExprKind::Try { .. }
        ) && self
            .bc_annotated_type(expr)
            .is_some_and(|ty| !self.bc_may_hold_storage_reference(&ty) && !self.bc_may_hold_borrowed_views(&ty))
    }

    /// Whether a method call can keep nothing it is given, whatever its body
    /// does (plan C20lo): the callee is a safe source function, no argument
    /// holds a borrow or a place for one, and a function it takes captures
    /// nothing and is given nothing borrowed. The same reasoning as
    /// `resolve_typed_inert_calls`, for a body that calls its argument.
    fn bc_call_has_nowhere_to_keep(&self, call: &Expr, env: &MoveEnv) -> bool {
        let ExprKind::MethodCall { object, args, named_args, .. } = &call.node else {
            return false;
        };
        let safe_source = self.bc_resolved_call_name(call).is_some_and(|callee| {
            self.source_function_symbols.contains(callee)
                && self.resolve_symbol(callee).is_some_and(|symbol| !symbol.unsafe_fn)
        });
        // A function, a variable whose function borrows nothing, or a closure
        // that mentions no local.
        let captures_nothing = |function: &Expr| match &strip_groups(function).node {
            ExprKind::Ident(name) => env.lookup(name).is_none_or(|var| {
                var.view_origins.is_empty()
                    && !env.loan_holders.values().flatten().any(|(holder, _)| *holder == var.binding)
            }),
            ExprKind::Closure { params, body, .. } => {
                let mut mentioned = Vec::new();
                super::typecheck::collect_expr_identifiers(body, &mut mentioned);
                mentioned.iter().all(|name| params.contains(name) || env.lookup(name).is_none())
            }
            _ => false,
        };
        let borrow_free = |argument: &Expr| {
            self.bc_annotated_type(argument).is_some_and(|ty| match self.resolve_type_aliases(&ty) {
                TypeKind::Ref { inner } | TypeKind::MutRef { inner } => {
                    self.bc_holds_nothing_borrowed(&self.resolve_type_aliases(&inner.node))
                }
                TypeKind::Fn { params, .. } => {
                    captures_nothing(argument)
                        && params.iter().all(|param| self.bc_holds_nothing_borrowed(&self.resolve_type_aliases(&param.node)))
                }
                ty => self.bc_holds_nothing_borrowed(&ty),
            })
        };
        safe_source && std::iter::once(&**object).chain(args).chain(named_args.iter().map(|(_, arg)| arg)).all(borrow_free)
    }

    /// `b[i]` lowered to a user `impl Index` (`fn index(self: &Self, ..)`):
    /// like the method call, its result may point into `b` (review of plan
    /// C20l: a reference result left `b` unborrowed).
    /// Whether the concrete `Type.index` behind `object[i]` may return what
    /// its index argument (slot 1) borrows; unknown implementations may.
    fn bc_user_index_retains(&self, object: &Expr, slot: usize) -> bool {
        let name = self.bc_annotated_type(object).and_then(|ty| match self.resolve_type_aliases(&ty) {
            TypeKind::Named { name, .. } => Some(name),
            TypeKind::Ref { inner } | TypeKind::MutRef { inner } => match self.resolve_type_aliases(&inner.node) {
                TypeKind::Named { name, .. } => Some(name),
                _ => None,
            },
            _ => None,
        });
        name.and_then(|name| self.result_retention.get(&format!("{name}.index")))
            .is_none_or(|slots| slots.contains(&slot))
    }

    /// The operands of `[]`: a user `index` takes them as arguments, so an
    /// owned one moves (plan C20fp: `o[st]` freed `st` in `index` and again
    /// at the caller's scope end); a builtin index only reads them.
    fn bc_index_operands(&mut self, expr: &Expr, indices: &[Expr], env: &mut MoveEnv) {
        let user = self.bc_is_user_index(expr);
        for idx in indices {
            if user && self.bc_receiver_is_move_type(idx) {
                self.bc_call_argument(idx, CallArgumentEffect::Consume, env);
            } else {
                self.bc_expr(idx, env, false);
            }
        }
        if user && let ExprKind::Index { object, .. } = &expr.node {
            let operands: Vec<&Expr> = std::iter::once(object.as_ref()).chain(indices).collect();
            self.bc_apply_implicit_call(expr, "index", &operands, env);
        }
    }

    /// Apply what a call that the source does not write out stores: the
    /// `to_string` of a value shown in a text and a user `index`. It may
    /// store through a reference that an operand holds (`*self.r = self.v`),
    /// like the same call written as a method (batch 25 review).
    fn bc_apply_implicit_call(&mut self, call: &Expr, method: &str, operands: &[&Expr], env: &mut MoveEnv) {
        // `c[i]` of a `C: Index[..]`: what the implementations store.
        if matches!(call.node, ExprKind::Index { .. })
            && let Some((stores, captured, slots)) = self.bc_open_trait_call_stores(call)
        {
            self.bc_apply_stores(call, &stores, &slots, &captured, env);
            return;
        }
        let type_of = |operand: &Expr| {
            self.bc_annotated_type(operand).or_else(|| match &strip_groups(operand).node {
                ExprKind::Ident(name) => env.lookup(name)?.ty.clone(),
                _ => None,
            })
        };
        let stores_nowhere = operands.iter().all(|operand| {
            type_of(operand).is_some_and(|ty| {
                let ty = self.bc_without_type_parameters(&self.bc_through_reference(&ty));
                self.bc_held_exclusive_targets(&ty, &[]) == HeldTargets::Nothing
            })
        });
        let Some(receiver) = operands.first().filter(|_| !stores_nowhere) else {
            return;
        };
        let callee = type_of(receiver).and_then(|ty| match self.bc_through_reference(&ty) {
            TypeKind::Named { name, .. } => Some(format!("{name}.{method}")),
            _ => None,
        });
        let slots: Vec<Vec<&Expr>> = operands.iter().map(|operand| vec![*operand]).collect();
        if let Some(callee) = callee
            && self
                .ownership_signature_index
                .get(&callee)
                .is_some_and(|summary| summary.direct_call_eligible && !summary.generic_template)
        {
            self.bc_apply_view_store_summary(call, &callee, &slots, env);
            return;
        }
        let stores: Vec<(usize, usize)> =
            (0..slots.len()).flat_map(|target| (0..slots.len()).map(move |source| (target, source))).collect();
        self.bc_apply_stores(call, &stores, &slots, &BTreeSet::new(), env);
    }

    /// Apply the `to_string` calls that a `...: Display` function's caller
    /// makes for the values of the tail.
    fn bc_apply_display_tail(&mut self, call: &Expr, env: &mut MoveEnv) {
        if !self.bc_is_display_variadic_call(call) {
            return;
        }
        let (ExprKind::Call { args, .. } | ExprKind::MethodCall { args, .. }) = &call.node else {
            return;
        };
        // A text or number among them stores nowhere, so the fixed
        // parameters need no exception.
        for argument in args {
            self.bc_apply_implicit_call(argument, "to_string", &[argument], env);
        }
    }

    /// Whether `a[i]` calls a user `index` that returns a value: a temporary
    /// like any call result, no part of `a` (batch 9 review 2: `const s =
    /// g[0].as_str()` outlived the `String`). A returned reference names a
    /// place `a` may own.
    fn bc_is_index_value(&self, expr: &Expr) -> bool {
        if !self.bc_is_user_index(expr) {
            return false;
        }
        let ExprKind::Index { object, .. } = &expr.node else {
            return false;
        };
        let is_reference =
            |ty: &TypeKind| matches!(self.resolve_type_aliases(ty), TypeKind::Ref { .. } | TypeKind::MutRef { .. });
        let container = self.bc_annotated_type(object).map(|ty| match self.resolve_type_aliases(&ty) {
            TypeKind::Ref { inner } | TypeKind::MutRef { inner } => self.resolve_type_aliases(&inner.node),
            other => other,
        });
        if let Some(TypeKind::Named { name, .. }) = container
            && let Some(result) = self.resolve_symbol(&format!("{name}.index")).and_then(|symbol| symbol.ty.clone())
        {
            return !is_reference(&result);
        }
        self.latest_annotation(expr.span).is_some_and(|annotation| {
            !annotation.auto_deref && annotation.ty.as_ref().is_some_and(|ty| !is_reference(ty))
        })
    }

    /// `g[i]` of a user `index` that returns a reference.
    fn bc_is_user_index_reference(&self, expr: &Expr) -> bool {
        let expr = strip_groups(expr);
        self.bc_is_user_index(expr) && !self.bc_is_index_value(expr)
    }

    fn bc_is_user_index(&self, expr: &Expr) -> bool {
        let ExprKind::Index { object, .. } = &expr.node else {
            return false;
        };
        self.bc_annotated_type(object).is_some_and(|ty| match self.resolve_type_aliases(&ty) {
            TypeKind::Named { name, .. } => name != "Array" && name != "String",
            TypeKind::Ref { inner } | TypeKind::MutRef { inner } => {
                matches!(self.resolve_type_aliases(&inner.node), TypeKind::Named { name, .. } if name != "Array" && name != "String")
            }
            _ => false,
        })
    }

    /// A reference result derives from the call's reference arguments
    /// (D-014; checked at the callee's `ret`). Until loan regions are
    /// flow-sensitive, each such argument's root stays borrowed for the rest
    /// of the enclosing scope, in the argument's own mode.
    fn bc_loan_reference_result(&mut self, expr: &Expr, env: &mut MoveEnv) {
        let mut borrowed: Vec<LentArgument> = Vec::new();
        let arguments: Vec<&Expr> = match &expr.node {
            ExprKind::Call { args, named_args, .. } => {
                args.iter().chain(named_args.iter().map(|(_, arg)| arg)).collect()
            }
            ExprKind::MethodCall { object, args, named_args, .. } => {
                if !self.bc_has_consuming_receiver(expr) {
                    borrowed.push(LentArgument {
                        argument: object,
                        exclusive: self.bc_has_explicit_exclusive_receiver(expr),
                        receiver_of: Some(expr),
                    });
                }
                args.iter().chain(named_args.iter().map(|(_, arg)| arg)).collect()
            }
            ExprKind::Index { object, indices } => {
                if self.bc_user_index_retains(object, 0) {
                    borrowed.push(LentArgument { argument: object, exclusive: false, receiver_of: Some(expr) });
                }
                if self.bc_user_index_retains(object, 1) {
                    indices.iter().collect()
                } else {
                    Vec::new()
                }
            }
            _ => Vec::new(),
        };
        // With retention facts, only the arguments the result may hold stay
        // borrowed (`first(&a, &b)` returning `a` leaves `b` free). What the
        // callee stores or captures is tracked by its own summaries.
        let retained = self.bc_result_retained_arguments(expr);
        let held = |argument: &Expr| {
            retained.as_ref().is_none_or(|kept| kept.iter().any(|kept| std::ptr::eq(*kept, argument)))
        };
        borrowed.retain(|receiver| held(receiver.argument));
        // A consumed receiver hands over the references it carries
        // (`f(&h).unwrap()` of an `Option[&String]`, plan C20ct: the
        // unwrapped reference left `h` unborrowed).
        if let ExprKind::MethodCall { object, .. } = &expr.node
            && self.bc_has_consuming_receiver(expr)
            && held(object)
        {
            self.bc_collect_argument_references(object, &mut borrowed);
        }
        for argument in arguments {
            if held(argument) {
                self.bc_collect_argument_references(argument, &mut borrowed);
            }
        }
        for LentArgument { argument, exclusive, receiver_of } in borrowed {
            // `r = next(r)`, `h.r = next(h.r)`: a shared reference read out of
            // a variable or a field is passed as it is. The result may refer
            // to what it refers to, not to `r` or `h`.
            if matches!(strip_casts(argument).node, ExprKind::Ident(_) | ExprKind::Field { .. })
                && self
                    .bc_annotated_type(argument)
                    .is_some_and(|ty| matches!(self.resolve_type_aliases(&ty), TypeKind::Ref { .. }) && !crate::evaluation::is_string_view_type(&ty))
            {
                self.bc_loan_held_references(argument, false, expr.span, env);
                continue;
            }
            // `it.next()` of an iterator that only holds shared references
            // returns one of them: it borrows what they refer to, and `it`
            // may move on (plan C20kx, C20hr).
            if receiver_of.is_some_and(|call| self.bc_result_passes_receiver_by(call, argument)) {
                self.bc_loan_held_references(argument, false, expr.span, env);
                continue;
            }
            let mut place = argument;
            // `&q[0]` lends the array it is an element of (plan C20jk), and
            // so does the receiver of `q[0].me()`, of `q[0].opt().unwrap()`
            // and of a user `q[0][i]` (batch 20 review); the element
            // `refs[0]` passed as it is lends only its referent.
            let mut addressed = receiver_of.is_some_and(|call| {
                self.bc_is_implicit_receiver_borrow(call, argument)
                    && self.bc_result_may_address_receiver(call, argument)
                    && !self.bc_is_array_index_copy(strip_groups(argument))
            });
            loop {
                match &place.node {
                    ExprKind::Group(inner) => place = inner,
                    ExprKind::Field { object, .. } => place = object,
                    // `id(g[&w])` may also refer to what the operand does.
                    ExprKind::Index { object, .. } if addressed && !self.bc_is_user_index(place) => place = object,
                    ExprKind::Unary { op: UnaryOpKind::Ref | UnaryOpKind::RefMut, expr: inner } => {
                        addressed = true;
                        place = inner;
                    }
                    // `first((&a) as &Array[String])`: the cast keeps the
                    // operand's loan (C20ev review 6).
                    ExprKind::Cast { expr: inner, .. } => place = inner,
                    _ => break,
                }
            }
            if let ExprKind::Ident(name) = &place.node
                && env.lookup(name).is_some()
            {
                let field = match &strip_groups(argument).node {
                    ExprKind::Unary { op: UnaryOpKind::Ref | UnaryOpKind::RefMut, expr: inner } => self.bc_root_field(inner, env),
                    // An auto-referenced receiver place (`b.names.get_ref(0)`)
                    // lends only its field, like `&b.names` (plan C20dj).
                    ExprKind::Field { .. } | ExprKind::Index { .. } => self.bc_root_field(argument, env),
                    _ => None,
                };
                env.mark_reference_borrowed(name, expr.span, exclusive, field);
                continue;
            }
            // Any other value (`id(id(&w))`, `id(k.opt(&w).unwrap())`,
            // `B { r: &w }.get()`) lends what it holds: the loans its own
            // operands made ended with them (batch 19 review: `two(id(id(&w)),
            // eat(w))` read a freed `w`).
            if matches!(strip_casts(argument).node, ExprKind::Ident(_)) {
                continue;
            }
            self.bc_loan_held_references(argument, exclusive, expr.span, env);
            // `(if c { a } else { b }).me()` borrows the place of either arm.
            if let Some(call) = receiver_of {
                let depth = env.reference_loan_depth();
                // `r = id(r).me()`: `id` returned what `r` refers to, and `r`
                // itself is free to change.
                let referent = self.bc_annotated_type(argument).is_some_and(|ty| {
                    matches!(self.resolve_type_aliases(&ty), TypeKind::Ref { inner }
                        if !matches!(self.resolve_type_aliases(&inner.node), TypeKind::Ref { .. } | TypeKind::MutRef { .. }))
                });
                for origin in self.bc_lent_receiver_origins(call, argument, env) {
                    if let Some(root) = origin.storage_root() {
                        let reference_variable = env.root(root).and_then(|variable| variable.ty.as_ref()).is_some_and(|ty| {
                            matches!(self.resolve_type_aliases(ty), TypeKind::Ref { .. })
                        });
                        if referent && reference_variable {
                            continue;
                        }
                        env.extend_holder_loan(root, exclusive, expr.span, depth);
                    }
                }
            }
        }
    }

    /// Keep what the reference `value` refers to borrowed for the enclosing
    /// scope.
    fn bc_loan_held_references(&self, value: &Expr, exclusive: bool, at: Span, env: &mut MoveEnv) {
        let depth = env.reference_loan_depth();
        let capabilities = if exclusive { self.bc_exclusive_roots(&[value], env) } else { BTreeSet::new() };
        for root in &capabilities {
            env.extend_holder_loan(root, true, at, depth);
        }
        for origin in self.bc_referent_view_origins(value, env) {
            if let Some(root) = origin.storage_root()
                && !capabilities.iter().any(|capability| capability.binding == root.binding)
            {
                env.extend_holder_loan(root, false, at, depth);
            }
        }
    }

    /// The references a call argument passes: the argument itself when it is
    /// a reference, else those inside an aggregate built in place
    /// (`take(R { r: &x })`, `first([&a, &b])`, `get(Some(&x))`), which the
    /// result may hold as well.
    fn bc_collect_argument_references<'e>(&self, argument: &'e Expr, borrowed: &mut Vec<LentArgument<'e>>) {
        let lent = |exclusive| LentArgument { argument, exclusive, receiver_of: None };
        match self.bc_annotated_type(argument).map(|ty| self.resolve_type_aliases(&ty)) {
            Some(TypeKind::Ref { inner }) if !matches!(inner.node, TypeKind::Str) => {
                borrowed.push(lent(false));
                return;
            }
            Some(TypeKind::MutRef { .. }) => {
                borrowed.push(lent(true));
                return;
            }
            Some(ty) if is_scalar_kind(&ty) => return,
            _ => {}
        }
        // With retention facts, only what the nested result may hold.
        let retained = match &argument.node {
            ExprKind::Call { .. } | ExprKind::MethodCall { .. } => self.bc_result_retained_arguments(argument),
            _ => None,
        };
        let held = |nested: &Expr| {
            retained.as_ref().is_none_or(|kept| kept.iter().any(|kept| std::ptr::eq(*kept, nested)))
        };
        match &argument.node {
            ExprKind::Group(inner) | ExprKind::Cast { expr: inner, .. } => {
                self.bc_collect_argument_references(inner, borrowed)
            }
            ExprKind::Unary { op: UnaryOpKind::Ref, .. } => borrowed.push(lent(false)),
            ExprKind::Unary { op: UnaryOpKind::RefMut, .. } => borrowed.push(lent(true)),
            ExprKind::StructInit { fields, .. } => {
                for (_, field) in fields {
                    self.bc_collect_argument_references(field, borrowed);
                }
            }
            ExprKind::ArrayLit(elements) => {
                for element in elements {
                    self.bc_collect_argument_references(element, borrowed);
                }
            }
            // An enum constructor or a call whose result may carry its
            // arguments' references.
            ExprKind::Call { args, named_args, .. } => {
                for nested in args.iter().chain(named_args.iter().map(|(_, arg)| arg)).filter(|nested| held(nested)) {
                    self.bc_collect_argument_references(nested, borrowed);
                }
            }
            // A method call likewise; its receiver is lent (or, consumed,
            // hands over what it carries): `Some(f(&h)).unwrap().unwrap()`
            // and `x.m(&h).unwrap()` (plan C20ct review).
            ExprKind::MethodCall { object, args, named_args, .. } => {
                if !held(object) {
                } else if self.bc_has_consuming_receiver(argument) {
                    self.bc_collect_argument_references(object, borrowed);
                } else {
                    borrowed.push(LentArgument {
                        argument: object,
                        exclusive: self.bc_has_explicit_exclusive_receiver(argument),
                        receiver_of: Some(argument),
                    });
                }
                for nested in args.iter().chain(named_args.iter().map(|(_, arg)| arg)).filter(|nested| held(nested)) {
                    self.bc_collect_argument_references(nested, borrowed);
                }
            }
            _ => {}
        }
    }

    /// The arguments (receiver included) whose borrows a call's result may
    /// hold, from source result-retention facts, verified QZI certificates
    /// or a closed set of indirect targets. `None`: no facts, any argument.
    fn bc_result_retained_arguments<'e>(&self, call: &'e Expr) -> Option<Vec<&'e Expr>> {
        let (slots, retained) = if let Some((callees, slots)) = self.bc_indirect_targets(call) {
            (slots, self.bc_indirect_result_retention(&callees)?)
        } else if let Some(slots) = self.retention_call_slots(call)
            && let Some(retained) = self.retention_call_summary(call)
        {
            (slots, retained.clone())
        } else {
            let callee = self.bc_resolved_call_name(call)?;
            let borrows = self.certified_borrows(callee)?;
            (self.ownership_call_argument_slots(call, callee)?, borrows.retained)
        };
        Some(
            retained
                .iter()
                .filter_map(|slot| slots.get(*slot))
                .flatten()
                .copied()
                .collect(),
        )
    }

    fn bc_expr_node(&mut self, expr: &Expr, env: &mut MoveEnv, consumed: bool) {
        match &expr.node {
            ExprKind::Ident(name) => {
                let Some(var) = env.lookup(name) else { return };
                // A view, a reference, a holder aggregate or a closure that
                // captured borrows (D-038 item 1) is unusable once an owner
                // it borrows is gone, however the borrow reached it
                // (`put(&g!, || *r)` stores a closure). The declared type
                // too: a callee annotation (`g()`) carries the result type.
                if !var.view_origins.is_empty()
                    && self.bc_annotated_type(expr).into_iter().chain(var.ty.clone()).any(|ty| {
                        self.bc_is_view_value(&ty)
                            || matches!(
                                self.resolve_type_aliases(&ty),
                                TypeKind::Ref { .. } | TypeKind::MutRef { .. } | TypeKind::Fn { .. }
                            )
                    })
                {
                    let kind = match var.ty.as_ref().map(|ty| self.resolve_type_aliases(ty)) {
                        Some(TypeKind::Str) => "string view",
                        Some(TypeKind::Ref { .. } | TypeKind::MutRef { .. }) => "reference",
                        Some(TypeKind::Fn { .. }) => "closure",
                        _ => "value",
                    };
                    for origin in &var.view_origins {
                        if let Some(root) = origin.storage_root()
                            && env.root(root).is_none_or(|var| var.moved_at.is_some())
                        {
                            self.push_error(
                                expr.span,
                                "S10",
                                format!(
                                    "{kind} `{name}` refers to an unavailable owner `{}`",
                                    root.name
                                ),
                            );
                        }
                    }
                }
                if let Some(borrowed_at) = var
                    .exclusive_borrow
                    .filter(|loan| loan.overlaps(env.field_access))
                    .map(|loan| loan.at)
                {
                    self.push_error(
                        expr.span,
                        "S10",
                        format!(
                            "cannot use `{name}` while it is exclusively borrowed (borrowed at {})",
                            self.loan_label(borrowed_at)
                        ),
                    );
                    return;
                }
                let is_move = var.ty.as_ref().is_some_and(|t| self.bc_is_move_type(t));
                if !is_move {
                    return;
                } // Copy type or unresolved generic: no tracking needed.

                // Use-after-move check (both consuming and non-consuming reads).
                if let Some((field, moved_at)) = var.moved_fields.first() {
                    let part = if field.starts_with('[') {
                        format!("element `{name}{field}`")
                    } else {
                        format!("field `{field}`")
                    };
                    self.push_error(
                        expr.span,
                        "S10",
                        format!(
                            "use of partially moved value '{}' ({} moved at {})",
                            name,
                            part,
                            self.span_label(*moved_at)
                        ),
                    );
                    return;
                }
                if let Some(moved_at) = var.moved_at {
                    self.push_error(
                        expr.span,
                        "S10",
                        format!(
                            "use of moved value '{}' (moved at {})",
                            name,
                            self.span_label(moved_at)
                        ),
                    );
                    return;
                }

                // A `free` hook's whole receiver cannot move on: the new owner
                // would destroy it and run the hook again (plan C20d,
                // `sink(self)` recursed until the stack overflowed). Its fields
                // may still move out (D-028).
                if consumed && env.destructor_receiver.as_deref() == Some(name.as_str()) {
                    self.push_error(
                        expr.span,
                        "S10",
                        format!(
                            "cannot move `{name}` out of its own `free` hook: its new owner would run the hook again; move its fields out instead"
                        ),
                    );
                    return;
                }
                if consumed && let Some(owner) = env.hook_parts.get(&var.binding) {
                    // The type check may have reported the arm already.
                    if self.errors.iter().any(|error| error.code == "S10" && error.span == expr.span) {
                        return;
                    }
                    self.push_error(
                        expr.span,
                        "S10",
                        format!(
                            "cannot move `{name}` out of `{owner}`, which has a `free` hook: the hook destroys the whole value; borrow `{name}` or clone it"
                        ),
                    );
                    return;
                }
                if consumed {
                    if !env.capture_once
                        && env.capture_boundary.is_some_and(|boundary| {
                            env.binding_depth(name).is_some_and(|depth| depth < boundary)
                        })
                    {
                        self.push_error(expr.span, "S10", format!(
                            "cannot move captured `{name}` out of a closure that can run more than once; borrow it (`&{name}`, a method or field) or use a `qo` call"));
                        return;
                    }
                    if let Some(loan) = var.pending_storage {
                        self.push_error(expr.span, "S10", format!(
                            "cannot move `{name}` while an evaluated operand needs its storage (observed at {})",
                            self.loan_label(loan.at)));
                        return;
                    }
                    if let Some(borrowed_at) = var.shared_borrow.map(|loan| loan.at) {
                        self.push_error(
                            expr.span,
                            "S10",
                            format!(
                                "cannot move `{name}` while it is shared-borrowed (borrowed at {})",
                                self.loan_label(borrowed_at)
                            ),
                        );
                        return;
                    }
                    if let Some(borrowed_at) = var.exclusive_borrow.map(|loan| loan.at) {
                        self.push_error(
                            expr.span,
                            "S10",
                            format!(
                                "cannot move `{name}` while it is exclusively borrowed (borrowed at {})",
                                self.loan_label(borrowed_at)
                            ),
                        );
                        return;
                    }
                    // A move inside a loop of an owner declared outside it is
                    // checked where the iteration ends (`bc_check_back_edge`):
                    // the path must reinitialize it, `break` or return first.
                    env.mark_moved(name, expr.span);
                }
            }

            ExprKind::Assign { target, value } => {
                // `*s_of(&c!) = c.s`: the target carries `c`'s exclusive
                // capability while the value uses `c` (review 2026-12-09).
                if let ExprKind::Unary { op: UnaryOpKind::Deref, expr: reference } = &strip_groups(target).node
                    && matches!(strip_groups(reference).node, ExprKind::Call { .. } | ExprKind::MethodCall { .. })
                {
                    self.bc_reject_aliased_carried_capabilities(&[reference.as_ref(), value.as_ref()], false, env);
                }
                if consumed
                    && let Some(name) = assignment_target_ident(target)
                    && env.lookup(name).is_some_and(|variable| {
                        variable.ty.as_ref().is_some_and(|ty| {
                            matches!(self.resolve_type_aliases(ty), TypeKind::Fn { .. })
                        })
                    })
                {
                    self.push_error(
                        expr.span,
                        "S10",
                        "a function-valued assignment cannot itself transfer ownership; assign first, then move the binding"
                            .to_string(),
                    );
                }
                // `a = ...` with `a` a reference variable rebinds it.
                let projected = assignment_target_ident(target).is_none();
                let reported = self.errors.len();
                self.bc_reject_borrowed_write_through(target, env, projected);
                let writable = self.errors.len() == reported;
                // `p.a = value` after `p.a` moved out reinitializes that
                // field (D-038 item 9): the target is not a read of the
                // moved field, and the field is whole again afterwards.
                // Assigning `p.a` after `p.a.b` moved replaces the rest of
                // the old `p.a` too (its remaining fields are destroyed).
                let restored_field = field_place(target).or_else(|| match &strip_groups(target).node {
                    ExprKind::Index { object, indices } => self.bc_constant_element(object, indices, env),
                    _ => None,
                }).filter(|(root, path)| {
                    let nested = format!("{path}.");
                    env.lookup(root).is_some_and(|var| {
                        var.moved_at.is_none()
                            && var.moved_fields.iter().any(|(moved, _)| moved == path || moved.starts_with(&nested))
                    })
                });
                if projected {
                    env.enter_observation_scope();
                    if restored_field.is_none() && !is_field_beside_moved(target, env) {
                        self.bc_place_observation(target, value, env);
                    }
                }
                // Mark target as being re-assigned so move-in-loop is suppressed
                // for `x = f(x)` patterns (value is immediately re-owned).
                let enclosing_reassignment = assignment_target_ident(target)
                    .is_some_and(|name| env.reassign_targets.contains(name));
                if let Some(name) = assignment_target_ident(target) {
                    env.reassign_targets.insert(name.to_string());
                }
                // Rebinding a reference whose new value does not read it
                // (`a = &x!` while `a` borrows `x`): the old value is dead
                // before the new one is taken, so its loans end first.
                if let Some(name) = assignment_target_ident(target)
                    && let Some(var) = env.lookup(name)
                    && var.ty.as_ref().is_some_and(|ty| {
                        matches!(self.resolve_type_aliases(ty), TypeKind::Ref { .. } | TypeKind::MutRef { .. })
                    })
                {
                    let holder = var.binding;
                    let mut read = Vec::new();
                    super::typecheck::collect_expr_identifiers(value, &mut read);
                    if !read.iter().any(|mentioned| mentioned == name) {
                        env.forget_holder(holder);
                    }
                }
                // `w.r = p` with `p: &T!` reborrows into the field (D-037).
                let consumed_value = !(projected && self.bc_is_exclusive_capability(value));
                self.bc_assigned_value(value, env, consumed_value);
                if projected {
                    self.bc_reject_write_into_moved(target, false, env);
                }
                if writable {
                    self.bc_reject_write_borrowed_by_value(target, value, projected, env);
                }
                // The value may itself move the field out (`p.a = f(p.a)`).
                // An element assigned again is owned again (D-048).
                if let Some((root, path)) = field_place(target).or_else(|| match &strip_groups(target).node {
                    ExprKind::Index { object, indices } => self.bc_constant_element(object, indices, env),
                    _ => None,
                }) && let Some(var) = env.lookup_mut(&root)
                    && var.moved_at.is_none()
                {
                    let nested = format!("{path}.");
                    var.moved_fields.retain(|(moved, _)| *moved != path && !moved.starts_with(&nested));
                }
                if let Some(name) = assignment_target_ident(target) {
                    if !enclosing_reassignment {
                        env.reassign_targets.remove(name);
                    }
                    env.reinit(name);
                    if let Some((holder, before)) = env.lookup(name).map(|var| (var.binding, var.view_origins.clone())) {
                        let rebinds_reference = env.lookup(name).and_then(|var| var.ty.as_ref()).is_some_and(|ty| {
                            matches!(self.resolve_type_aliases(ty), TypeKind::Ref { .. } | TypeKind::MutRef { .. })
                        });
                        if rebinds_reference {
                            let ty = env.lookup(name).and_then(|var| var.ty.clone());
                            let roots = self.bc_declared_binding_origins(ty.as_ref(), value, env);
                            self.bc_bind_view_origins(name, value, roots, env);
                        } else {
                            self.bc_bind_view(name, value, env);
                        }
                        // `v = value` replaces what `v` held: borrows only the
                        // old value held end here (D-038 item 9).
                        let kept: BTreeSet<BindingId> = env
                            .lookup(name)
                            .map(|var| {
                                var.view_origins
                                    .iter()
                                    .filter_map(|origin| origin.storage_root().map(|root| root.binding))
                                    .collect()
                            })
                            .unwrap_or_default();
                        let released: BTreeSet<OwnerRoot> = before
                            .iter()
                            .filter_map(|origin| origin.storage_root().cloned())
                            .filter(|root| !kept.contains(&root.binding))
                            .collect();
                        for root in released {
                            env.release_holder(&root, holder);
                        }
                        // A rebound reference (`a = &x` inside a branch or a
                        // loop) borrows its new referents for as long as it
                        // lives, not only for the block of the assignment.
                        let reference = env.lookup(name).and_then(|var| var.ty.as_ref()).and_then(|ty| {
                            match self.resolve_type_aliases(ty) {
                                TypeKind::Ref { inner } if !matches!(inner.node, TypeKind::Str) => Some(false),
                                TypeKind::MutRef { .. } => Some(true),
                                _ => None,
                            }
                        });
                        if let Some(exclusive) = reference
                            && let Some(depth) = env.binding_depth(name)
                        {
                            let roots: Vec<OwnerRoot> = env
                                .lookup(name)
                                .map(|var| var.view_origins.iter().filter_map(|origin| origin.storage_root().cloned()).collect())
                                .unwrap_or_default();
                            for root in roots {
                                env.extend_holder_loan(&root, exclusive, value.span, depth);
                            }
                        }
                        let transfers_result = consumed
                            && env
                                .lookup(name)
                                .and_then(|var| var.ty.as_ref())
                                .is_some_and(|ty| {
                                    self.bc_is_move_type(ty)
                                        && !matches!(
                                            self.resolve_type_aliases(ty),
                                            TypeKind::Fn { .. }
                                        )
                                });
                        if transfers_result {
                            // The assignment value is the newly stored owner,
                            // so transferring it also consumes its destination.
                            // This write reinitialized the owner on this path,
                            // including when its declaration precedes a loop.
                            env.reassign_targets.insert(name.to_string());
                            self.bc_expr(target, env, true);
                            if !enclosing_reassignment {
                                env.reassign_targets.remove(name);
                            }
                        }
                    } else {
                        self.bc_reject_view_escape(value, env, "store");
                    }
                } else if let Some(slot) = self.bc_local_reference_slot(target, env) {
                    // `*pp = value` with `pp = &r!` rebinds the local
                    // reference `r` (plan C20ap): the value must outlive `r`,
                    // and `r` now refers to what the value refers to.
                    let origins = self.bc_referent_view_origins(value, env);
                    let mut escaped = false;
                    for origin in &origins {
                        match origin {
                            ViewOrigin::Temporary | ViewOrigin::UnverifiedCall => {
                                self.bc_reject_origin_escape(value, &origins, env, "store");
                                escaped = true;
                                break;
                            }
                            ViewOrigin::Owner(owner) if owner.scope_depth > slot.scope_depth => {
                                escaped = true;
                                self.push_error(
                                    value.span,
                                    "S10",
                                    format!("`{}` would outlive `{}`, whose view is stored in it", slot.name, owner.name),
                                );
                            }
                            _ => {}
                        }
                    }
                    if !escaped && let Some(variable) = env.root(&slot) {
                        let binding = variable.binding;
                        let released: Vec<OwnerRoot> = variable
                            .view_origins
                            .iter()
                            .filter_map(|origin| origin.storage_root().cloned())
                            .filter(|old| !origins.iter().any(|new| new.storage_root().is_some_and(|new| new.binding == old.binding)))
                            .collect();
                        // What `r` now borrows stays borrowed while `r` lives,
                        // also past the scope of this write.
                        for root in origins.iter().filter_map(ViewOrigin::storage_root) {
                            env.extend_holder_loan(root, false, value.span, slot.scope_depth);
                        }
                        if let Some(variable) = env.root_mut(&slot) {
                            variable.view_origins = origins;
                            variable.field_origins = None;
                        }
                        for old in released {
                            env.release_holder(&old, binding);
                        }
                    }
                } else if let Some(root) = self.bc_local_container_root(target, env) {
                    // D-037: a view stored in a field or element of a local
                    // aggregate keeps its owner borrowed while the aggregate
                    // lives; an owner in a deeper scope would not outlive it.
                    let mut origins = self.bc_referent_view_origins(value, env);
                    let depth = env.binding_depth(&root).unwrap_or(0);
                    let container = env.owner_root(&root).map(|owner| owner.binding);
                    // One error for a temporary, not one more of the record
                    // below.
                    if origins.remove(&ViewOrigin::Temporary) {
                        self.push_error(
                            value.span,
                            "S10",
                            format!(
                                "cannot store a string view or reference to a temporary owner in `{root}`; keep the owner in a local binding"
                            ),
                        );
                    }
                    for origin in &origins {
                        match origin {
                            // `s.r = &s.a`: writing `s.a` (or moving `s`) later
                            // would change or free what `s.r` points to.
                            ViewOrigin::Owner(owner) if Some(owner.binding) == container => self.push_error(
                                value.span,
                                "S10",
                                format!("cannot store a view of or reference to `{root}` inside `{root}` itself"),
                            ),
                            ViewOrigin::UnverifiedCall => {
                                self.bc_reject_origin_escape(value, &origins, env, "store");
                                break;
                            }
                            ViewOrigin::Owner(owner) if owner.scope_depth > depth => self.push_error(
                                value.span,
                                "S10",
                                format!("`{root}` would outlive `{}`, whose view is stored in it", owner.name),
                            ),
                            _ => {}
                        }
                    }
                    // The attribution must still describe exactly what `h`
                    // holds (a branch merge may have added origins).
                    let attributed = env.lookup(&root).and_then(OwnedVar::exact_field_origins);
                    let parts = self.bc_value_field_origins(value, env);
                    let viewed = self.bc_added_view_targets(&root, value, env);
                    if let Some(variable) = env.lookup_mut(&root) {
                        variable.views_targets.extend(viewed);
                    }
                    self.bc_record_views_in(target, origins, &[value], true, env);
                    // `h.f = value` replaces what `h.f` held: what no other
                    // field of `h` holds is released (D-038 item 6), also
                    // through nested fields (`h.i.s`, plan C20cc).
                    if let Some((object_name, path)) = self.bc_field_path(target)
                        && object_name == root
                        && let Some(mut map) = attributed
                        && let Some(holder) = env.lookup(&root).map(|var| var.binding)
                    {
                        let before: BTreeSet<ViewOrigin> = map.values().flatten().cloned().collect();
                        field_origins_store(&mut map, &path, parts);
                        let after: BTreeSet<ViewOrigin> = map.values().flatten().cloned().collect();
                        let kept_roots: BTreeSet<BindingId> = after
                            .iter()
                            .filter_map(|origin| origin.storage_root().map(|root| root.binding))
                            .collect();
                        let released: Vec<OwnerRoot> = before
                            .difference(&after)
                            .filter_map(|origin| origin.storage_root().cloned())
                            .filter(|released| !kept_roots.contains(&released.binding))
                            .collect();
                        if let Some(depth) = env.binding_depth(&root) {
                            let variable = env.scopes[depth].get_mut(&root).expect("binding exists");
                            variable.view_origins = after;
                            variable.field_origins = Some(map);
                        }
                        for released in released {
                            env.release_holder(&released, holder);
                        }
                    }
                    if consumed && self.bc_receiver_is_move_type(target) {
                        self.bc_reject_partial_move(target);
                    }
                } else {
                    // Through a parameter only the caller's borrows may be
                    // stored: a local's view or reference (`out.r = &x`,
                    // `out.r = r`, `out.r = t.r`) would outlive the call.
                    let origins = self.bc_referent_view_origins(value, env);
                    match origins.iter().find(|origin| !matches!(origin, ViewOrigin::Parameter { .. })) {
                        Some(ViewOrigin::Owner(owner)) => self.push_error(
                            value.span,
                            "S10",
                            format!(
                                "cannot store a view of or reference to `{0}` here: it would outlive `{0}`",
                                owner.name
                            ),
                        ),
                        Some(_) => self.bc_reject_origin_escape(value, &origins, env, "store"),
                        None => {}
                    }
                    // `s.r = &s.a` through `s: &S!` (or `self`): the value would
                    // point into itself. Only a view or reference read back out
                    // of the parameter (`s.r = s.other_r`) carries what it
                    // borrows rather than its own storage.
                    // What an earlier store left in it is not its own storage
                    // (`a.r = w; a.r = w;`, plan C20kp), and a slot of texts
                    // or references takes back what was copied out of it
                    // (`const x = *a; *a = x;`, plan C20km).
                    if let Some(name) = projection_root_ident(target)
                        && let Some(variable) = env.lookup(name)
                        && !variable.ty.as_ref().is_some_and(|ty| self.bc_is_view_slot(ty))
                        && let binding = variable.binding
                        && let own = variable.view_origins.clone()
                        && origins.iter().any(|origin| {
                            matches!(origin, ViewOrigin::Parameter { reference_root, .. }
                                if reference_root.as_ref().is_none_or(|root| root.binding == binding))
                                && own.iter().any(|owned| same_origin_any_field(owned, origin))
                        })
                    {
                        if !self.bc_is_copied_out_of(value, binding, env)
                            && !self.bc_text_lies_outside(value, binding, name, env)
                        {
                            self.push_error(
                                value.span,
                                "S10",
                                format!("cannot store a view of or reference to `{name}` inside `{name}` itself"),
                            );
                        }
                    }
                    // A parameter's view stored through a place (`h.v = o.as_str()`,
                    // `*h = view`, `h[0] = view`): record it so callers keep the
                    // argument's owner borrowed (`param_view_stores`).
                    if origins.iter().all(|origin| matches!(origin, ViewOrigin::Parameter { .. })) {
                        self.bc_record_stored_views(target, origins, &[value], env);
                    }
                    if consumed && self.bc_receiver_is_move_type(target) {
                        // Moving that value back out needs a normalized place
                        // transfer; do not re-evaluate the destination here.
                        self.bc_reject_partial_move(target);
                    }
                }
                if projected {
                    env.exit_scope();
                }
            }

            ExprKind::CompoundAssign { target, value, .. } => {
                // Read-modify-write: no ownership transfer.
                let reported = self.errors.len();
                self.bc_reject_borrowed_write(target, env);
                let writable = self.errors.len() == reported;
                let projected = assignment_target_ident(target).is_none();
                if projected {
                    env.enter_observation_scope();
                    if !is_field_beside_moved(target, env) {
                        self.bc_place_observation(target, value, env);
                    }
                } else {
                    self.bc_expr(target, env, false);
                }
                self.bc_assigned_value(value, env, false);
                if writable {
                    self.bc_reject_write_borrowed_by_value(target, value, true, env);
                }
                if projected {
                    self.bc_reject_write_into_moved(target, true, env);
                    env.exit_scope();
                }
            }

            ExprKind::IncDec { expr: inner, .. } => {
                // In-place mutation: not a move.
                self.bc_reject_borrowed_write(inner, env);
                if assignment_target_ident(inner).is_some() {
                    self.bc_expr(inner, env, false);
                } else {
                    // An index of the place may neither replace nor move
                    // what holds it (`a.v[rebuild(&a!)]++`).
                    env.enter_observation_scope();
                    if !is_field_beside_moved(inner, env) {
                        self.bc_place_observation(inner, inner, env);
                    }
                    self.bc_reject_write_into_moved(inner, true, env);
                    env.exit_scope();
                }
            }

            ExprKind::Call {
                callee,
                args,
                named_args,
                ..
            } => {
                // A `match`/`if` callee is a temporary destroyed after the
                // call: an arm yielding an outer owner moves it, as code
                // generation does (`(if c { f } else { g })()`, review
                // 2026-12-09: `f` stayed usable after being freed).
                let temporary_callee = matches!(strip_groups(callee).node, ExprKind::Match { .. });
                self.bc_expr(callee, env, temporary_callee);
                // A resolved safe source function cannot currently return,
                // store, or capture a non-string reference. Give its
                // direct-call arguments a synthetic lexical scope so an
                // address taken only for that call ends when the call returns.
                // Function values, foreign/unsafe calls, variadics, and QZI
                // interfaces remain opaque and retain the surrounding loan.
                let direct_call = self.bc_resolved_direct_call(expr) || self.bc_indirect_direct_call(expr);
                // Keep an owner-backed string argument alive through sibling
                // argument evaluation. This region is only a local evaluation
                // guard; returned views are propagated separately and it is
                // not an opaque-callee escape certificate.
                let view_arguments = args
                    .iter()
                    .chain(named_args.iter().map(|(_, arg)| arg))
                    .any(|argument| !self.bc_view_origins(argument, env).is_empty())
                    || self.bc_is_display_variadic_call(expr);
                let owned_callee = self.bc_annotated_type(callee).is_some_and(|ty| {
                    matches!(self.resolve_type_aliases(&ty), TypeKind::Fn { .. })
                });
                if direct_call || view_arguments || owned_callee {
                    if direct_call || view_arguments {
                        env.enter_scope();
                    } else {
                        env.enter_observation_scope();
                    }
                    if owned_callee {
                        self.bc_loan_observation(callee, env);
                    }
                }
                let all_arguments: Vec<&Expr> =
                    args.iter().chain(named_args.iter().map(|(_, arg)| arg)).collect();
                if !direct_call {
                    self.bc_note_uncertified_call(expr, &all_arguments);
                }
                let exclusive_slots = self.bc_exclusive_argument_slots(expr, &all_arguments);
                self.bc_reject_aliased_exclusive_arguments(&all_arguments, &exclusive_slots);
                self.bc_reject_aliased_carried_capabilities(&all_arguments, true, env);
                self.bc_reject_borrowed_thread_arguments(expr, env);
                let argument_origins: Vec<BTreeSet<ViewOrigin>> = all_arguments
                    .iter()
                    .map(|argument| self.bc_referent_view_origins(argument, env))
                    .collect();
                for (index, name, arg) in self.bc_argument_schedule(expr) {
                    let reserved = self.bc_reserve_earlier_arguments(&all_arguments, arg, env);
                    self.bc_call_argument(
                        arg,
                        self.bc_call_argument_effect(expr, index, name),
                        env,
                    );
                    for place in reserved.into_iter().rev() {
                        env.release_reserved_place(place);
                    }
                }
                if direct_call || view_arguments || owned_callee {
                    env.exit_scope();
                }
                // An exclusive address argument (`add(&items!, v)`) can
                // receive the other arguments' views, and through a `fn`
                // value what the value itself borrows (a closure storing its
                // captured view: `|q| q.push(r)`, review 2026-12-09).
                let callee_value = (!direct_call).then_some(callee.as_ref());
                let callee_origins: BTreeSet<ViewOrigin> = callee_value
                    .map(|callee| self.bc_view_origins(callee, env))
                    .unwrap_or_default();
                // A callee with store summaries stores exactly what they
                // say (`bc_apply_param_view_stores`; plan C20aa: `f(&d!,
                // &out!)` storing `d`'s view into `out` was taken to store
                // `out` into `d` as well).
                let summarized = self.bc_call_has_store_summaries(expr);
                let opaque = if summarized { None } else { self.bc_opaque_parameter_types(expr) };
                for (position, argument) in all_arguments.iter().enumerate().filter(|_| !summarized) {
                    if let Some(target) = self.bc_exclusive_address_argument(argument) {
                        if let Some(sources) = opaque
                            .as_ref()
                            .and_then(|types| self.bc_opaque_store_sources(position, &all_arguments, types, env))
                        {
                            let held = sources.iter().flat_map(|source| self.bc_view_origins(source, env)).collect();
                            if !self.bc_store_into_reference_slot(argument, &held, env) {
                                self.bc_record_stored_views(target, held, &sources, env);
                            }
                            continue;
                        }
                        let others: BTreeSet<ViewOrigin> = argument_origins
                            .iter()
                            .enumerate()
                            .filter(|(other, _)| *other != position)
                            .flat_map(|(_, origins)| origins.iter().cloned())
                            .chain(callee_origins.iter().cloned())
                            .collect();
                        let sources: Vec<&Expr> = all_arguments
                            .iter()
                            .enumerate()
                            .filter(|(other, _)| *other != position)
                            .map(|(_, argument)| *argument)
                            .chain(callee_value)
                            .collect();
                        if !self.bc_store_into_reference_slot(argument, &others, env) {
                            self.bc_record_stored_views(target, others, &sources, env);
                        }
                    }
                }
                if !summarized {
                    self.bc_apply_unknown_holder_stores(expr, &all_arguments, env);
                }
                self.bc_apply_param_view_stores(expr, env);
                self.bc_apply_display_tail(expr, env);
            }

            ExprKind::MethodCall {
                object,
                method,
                args,
                named_args,
                ..
            } => {
                // `w.items.push(w.next())` finds `w.items` after `w.next()`
                // ran (D-052), so nothing has to keep what holds it.
                let late_receiver = self.bc_finds_receiver_after_arguments(expr, object);
                // `(&w!).n_mut()` borrows `w` for the call exactly as the
                // automatic receiver borrow of `w.n_mut()` does; checking the
                // explicit `&w!` as a value first made the receiver
                // activation conflict with that same loan (C3).
                let object = explicit_borrow_receiver(object);
                self.bc_check_contiguous_element_value_read(expr, object);
                // A `dyn` call's receiver mode comes from the trait method's
                // declared `self` (there is no resolved callee to ask).
                let shared_receiver = self.bc_has_explicit_shared_receiver(expr)
                    || self.bc_dynamic_receiver_is(object, method, false);
                let exclusive_receiver = self.bc_has_explicit_exclusive_receiver(expr)
                    || self.bc_dynamic_receiver_is(object, method, true);
                let view_receiver = !self.bc_view_origins(object, env).is_empty();
                let view_arguments = args
                    .iter()
                    .chain(named_args.iter().map(|(_, arg)| arg))
                    .any(|argument| !self.bc_view_origins(argument, env).is_empty())
                    || self.bc_is_display_variadic_call(expr);
                let consuming_receiver = if self.bc_is_dynamic_receiver(object) {
                    self.bc_dynamic_call_consumes(object, method)
                } else {
                    self.bc_has_consuming_receiver(expr)
                };
                // Two-phase receiver borrow (audit 2026-12-07): an exclusive
                // receiver is only reserved while the arguments run, so they
                // may read it (`a.push(a.len())`). The write check and the
                // loan happen after them; a loan an argument passes into the
                // call (`a.f(&a)`, `a.push(a.get(0))`) or a move of the
                // receiver's root then conflicts.
                // A mutating method can store its view arguments in the
                // receiver (`items.push(owner.as_str())`): the receiver now
                // depends on their owners as well.
                let stored_origins: BTreeSet<ViewOrigin> = if exclusive_receiver {
                    args.iter()
                        .chain(named_args.iter().map(|(_, arg)| arg))
                        // `items.push(&x)`: a reference argument borrows its
                        // referent's root (D-037).
                        .flat_map(|argument| self.bc_referent_view_origins(argument, env))
                        .collect()
                } else {
                    BTreeSet::new()
                };
                // An exclusive address argument (`keep(&h!, &o)`) can receive
                // the receiver's and the other arguments' views, as in calls.
                let method_arguments: Vec<&Expr> =
                    args.iter().chain(named_args.iter().map(|(_, arg)| arg)).collect();
                {
                    self.bc_reject_borrowed_thread_arguments(expr, env);
                    let mut exclusive_slots = self.bc_exclusive_argument_slots(expr, &method_arguments);
                    exclusive_slots.push(
                        self.bc_has_explicit_exclusive_receiver(expr)
                            || self.exclusive_bound_calls.contains(&(expr.span.start, expr.span.end)),
                    );
                    let operands: Vec<&Expr> =
                        method_arguments.iter().copied().chain(std::iter::once(object.as_ref())).collect();
                    self.bc_reject_aliased_exclusive_arguments(&operands, &exclusive_slots);
                    self.bc_reject_aliased_carried_capabilities(&operands, true, env);
                }
                let method_argument_origins: Vec<BTreeSet<ViewOrigin>> = method_arguments
                    .iter()
                    .map(|argument| self.bc_referent_view_origins(argument, env))
                    .collect();
                let receiver_origins = self.bc_view_origins(object, env);
                // The type's own consuming method may receive a `free`
                // hook's whole receiver (`self.close()` in `Child.free`):
                // it follows the hook's protocol (plan C20d).
                let hook_receiver = consuming_receiver
                    && matches!(&strip_groups(object).node, ExprKind::Ident(name)
                        if env.destructor_receiver.as_deref() == Some(name.as_str()));
                let saved_receiver = if hook_receiver { env.destructor_receiver.take() } else { None };
                if consuming_receiver {
                    self.bc_reject_moved_holder_capability(object, env);
                }
                // `a.get_ref(0).p.add(k)` with `self: &P` hands `add` the
                // address of `p` in the array, also of a `Copy` `p` (batch 20
                // review: `k` freed the element).
                if !consuming_receiver {
                    self.bc_note_lent_place(object);
                }
                self.bc_expr(object, env, consuming_receiver);
                if saved_receiver.is_some() {
                    env.destructor_receiver = saved_receiver;
                }
                let pending_receiver = !consuming_receiver
                    && !exclusive_receiver
                    && self.bc_receiver_is_move_type(object);
                // D-031: a statically dispatched method or module function
                // whose effects are fully described ends its arguments'
                // temporary loans after the call, like a direct source call.
                let direct_call = !self.bc_is_dynamic_receiver(object) && self.bc_resolved_direct_call(expr);
                if !direct_call {
                    let arguments: Vec<&Expr> =
                        args.iter().chain(named_args.iter().map(|(_, arg)| arg)).collect();
                    self.bc_note_uncertified_call(expr, &arguments);
                }
                if shared_receiver
                    || exclusive_receiver
                    || view_receiver
                    || view_arguments
                    || pending_receiver
                    || direct_call
                {
                    if shared_receiver || exclusive_receiver || view_receiver || view_arguments || direct_call {
                        env.enter_scope();
                    } else {
                        env.enter_observation_scope();
                    }
                    if shared_receiver {
                        self.bc_mark_shared_receiver_loan(object, env, expr.span);
                    }
                    // An exclusive receiver's own view loan starts at its
                    // activation, after the arguments; registering it here
                    // would make the activation conflict with itself
                    // (`self.keys.try_reserve(n)` through `self: &T!`).
                    if !exclusive_receiver {
                        self.bc_loan_view_argument(object, env);
                    }
                    if pending_receiver {
                        self.bc_loan_observation(object, env);
                    }
                }
                let reserved =
                    if exclusive_receiver && !late_receiver { self.bc_reserve_exclusive_place(object, env) } else { None };
                if late_receiver {
                    let arguments: Vec<&Expr> =
                        args.iter().chain(named_args.iter().map(|(_, arg)| arg)).chain([object.as_ref()]).collect();
                    self.bc_reject_rebound_place(object, true, &arguments, env);
                }
                for (index, name, arg) in self.bc_argument_schedule(expr) {
                    let reserved_arguments = self.bc_reserve_earlier_arguments(&method_arguments, arg, env);
                    if direct_call || self.bc_is_display_variadic_call(expr) {
                        self.bc_call_argument(
                            arg,
                            self.bc_call_argument_effect(expr, index, name),
                            env,
                        );
                    } else {
                        // `S.Has(p)` with `p: &T!` reborrows into the payload;
                        // the bound value keeps `p` exclusively borrowed.
                        let constructor = matches!(&object.node, ExprKind::Ident(name)
                            if self.enums.get(name).is_some_and(|info| info.variants.contains_key(method)));
                        let consumed = !(constructor && self.bc_is_exclusive_capability(arg));
                        // An `&T!` argument moved into the callee lets it
                        // write through it (plan C20t, method arguments).
                        if consumed {
                            self.bc_reject_exclusive_capability_write(arg, env);
                        }
                        self.bc_expr(arg, env, consumed);
                        self.bc_loan_view_argument(arg, env);
                    }
                    for place in reserved_arguments.into_iter().rev() {
                        env.release_reserved_place(place);
                    }
                }
                if let Some(place) = reserved {
                    env.release_reserved_place(place);
                }
                if exclusive_receiver {
                    self.bc_activate_exclusive_receiver(object, env, expr.span);
                    self.bc_loan_view_argument(object, env);
                }
                // `t.bump()` on a bounded `T` whose trait method takes
                // `self: &Self!` writes the receiver: after the arguments (as
                // the two-phase borrow of a resolved method), it must not be
                // borrowed by anything still live (review 2026-12-13: a live
                // `&t`, a reference from `t.get()` or an argument `&t` saw the
                // mutation). The impl is unknown here, so nothing else is
                // assumed about it.
                if !exclusive_receiver
                    && self.exclusive_bound_calls.contains(&(expr.span.start, expr.span.end))
                    && let Some(name) = projection_root_ident(object)
                {
                    self.bc_reject_loaned_write(object, name, env);
                }
                if shared_receiver
                    || exclusive_receiver
                    || view_receiver
                    || view_arguments
                    || pending_receiver
                    || direct_call
                {
                    env.exit_scope();
                }
                self.bc_record_stored_views(object, stored_origins, &method_arguments, env);
                let summarized = self.bc_call_has_store_summaries(expr);
                let opaque = if summarized { None } else { self.bc_opaque_parameter_types(expr) };
                for (position, argument) in method_arguments.iter().enumerate().filter(|_| !summarized) {
                    if let Some(target) = self.bc_exclusive_address_argument(argument) {
                        if let Some(sources) = opaque
                            .as_ref()
                            .and_then(|types| self.bc_opaque_store_sources(position, &method_arguments, types, env))
                        {
                            let held = sources.iter().flat_map(|source| self.bc_view_origins(source, env)).collect();
                            if !self.bc_store_into_reference_slot(argument, &held, env) {
                                self.bc_record_stored_views(target, held, &sources, env);
                            }
                            continue;
                        }
                        let others: BTreeSet<ViewOrigin> = method_argument_origins
                            .iter()
                            .enumerate()
                            .filter(|(other, _)| *other != position)
                            .flat_map(|(_, origins)| origins.iter().cloned())
                            .chain(receiver_origins.iter().cloned())
                            .collect();
                        let sources: Vec<&Expr> = method_arguments
                            .iter()
                            .enumerate()
                            .filter(|(other, _)| *other != position)
                            .map(|(_, argument)| *argument)
                            .chain(std::iter::once(object.as_ref()))
                            .collect();
                        if !self.bc_store_into_reference_slot(argument, &others, env) {
                            self.bc_record_stored_views(target, others, &sources, env);
                        }
                    }
                }
                if !summarized {
                    let operands: Vec<&Expr> = std::iter::once(object.as_ref()).chain(method_arguments.iter().copied()).collect();
                    self.bc_apply_unknown_holder_stores(expr, &operands, env);
                }
                self.bc_apply_param_view_stores(expr, env);
                self.bc_apply_display_tail(expr, env);
            }

            ExprKind::Binary { left, op, right } => {
                // Arithmetic / comparison: reads both operands, no move.
                self.bc_expr(left, env, false);
                if matches!(op, BinOpKind::AndAnd | BinOpKind::OrOr) {
                    let mut right_env = env.clone();
                    self.bc_expr(right, &mut right_env, false);
                    env.apply_branch_moves(&right_env);
                } else {
                    env.enter_observation_scope();
                    self.bc_loan_observation(left, env);
                    self.bc_expr(right, env, false);
                    env.exit_scope();
                }
            }

            ExprKind::Unary {
                expr: inner,
                op: op @ (UnaryOpKind::Ref | UnaryOpKind::RefMut),
            } => {
                // Evaluate the place before recording the new loan so taking
                // an exclusive reference does not conflict with its own read.
                self.bc_expr(inner, env, false);
                // `&p.a.b` borrows its root `p` as a whole (lexical loans do
                // not yet distinguish disjoint fields).
                // `&a[i]` of a fixed array borrows `a` as a whole (plan item
                // 53; elements are not distinguished).
                let mut place = inner;
                loop {
                    match &place.node {
                        ExprKind::Group(grouped) => place = grouped,
                        ExprKind::Field { object, .. } | ExprKind::Index { object, .. } => place = object,
                        _ => break,
                    }
                }
                if let ExprKind::Ident(name) = &place.node {
                    // `&p.a` borrows only `p.a` (D-037 item 2); loans of other
                    // fields of `p` do not conflict with it.
                    let field = self.bc_root_field(inner, env);
                    let existing = env.lookup(name).cloned().map(|mut value| {
                        value.exclusive_borrow = value.exclusive_borrow.filter(|loan| loan.overlaps(field));
                        value.shared_borrow = value.shared_borrow.filter(|loan| loan.overlaps(field));
                        value.pending_storage = value.pending_storage.filter(|loan| loan.overlaps(field));
                        value
                    });
                    match op {
                        UnaryOpKind::Ref
                            if existing
                                .as_ref()
                                .and_then(|value| value.exclusive_borrow)
                                .is_some() =>
                        {
                            let borrowed_at = existing
                                .and_then(|value| value.exclusive_borrow)
                                .map(|loan| loan.at)
                                .expect("exclusive loan was checked");
                            self.push_error(
                                expr.span,
                                "S10",
                                format!("cannot shared-borrow `{name}` while it is exclusively borrowed (borrowed at {})", self.loan_label(borrowed_at)),
                            );
                        }
                        UnaryOpKind::RefMut
                            if existing
                                .as_ref()
                                .and_then(|value| value.shared_borrow)
                                .is_some()
                                || existing
                                    .as_ref()
                                    .and_then(|value| value.exclusive_borrow)
                                    .is_some()
                                || existing
                                    .as_ref()
                                    .and_then(|value| value.pending_storage)
                                    .is_some() =>
                        {
                            let borrowed_at = existing
                                .as_ref()
                                .and_then(|value| value.exclusive_borrow)
                                .map(|loan| loan.at)
                                .or_else(|| {
                                    existing
                                        .as_ref()
                                        .and_then(|value| value.shared_borrow)
                                        .map(|loan| loan.at)
                                })
                                .or_else(|| {
                                    existing
                                        .as_ref()
                                        .and_then(|value| value.pending_storage)
                                        .map(|loan| loan.at)
                                })
                                .expect("conflicting loan was checked");
                            self.push_error(
                                expr.span,
                                "S10",
                                format!("cannot exclusively borrow `{name}` while it is already borrowed (borrowed at {})", self.loan_label(borrowed_at)),
                            );
                        }
                        // `&h` of a holder of `&T!` cannot write through
                        // `h.r`: a `&T!` reached through `&H` is shared
                        // (plan C20dg).
                        UnaryOpKind::Ref => env.mark_reference_borrowed(name, expr.span, false, field),
                        UnaryOpKind::RefMut => {
                            self.bc_reject_writes_into_held_referents(inner, env, expr.span);
                            env.mark_reference_borrowed(name, expr.span, true, field)
                        }
                        _ => unreachable!("borrow expression has a reference operator"),
                    }
                }
            }

            ExprKind::Unary {
                op: UnaryOpKind::Deref,
                expr: inner,
            } => {
                // `*r` of a fixed array of plain `Copy` words copies it.
                let plain_copy = self
                    .bc_annotated_type(expr)
                    .is_some_and(|ty| self.is_plain_copy_array(&ty));
                if consumed
                    && !plain_copy
                    && self.bc_receiver_is_move_type(expr)
                    && self.bc_is_safe_reference_expr(inner)
                    && !env.allows_destructor_projection_move(expr)
                {
                    self.bc_reject_partial_move(expr);
                }
                self.bc_expr(inner, env, false);
            }

            ExprKind::Unary { expr: inner, .. } => {
                self.bc_expr(inner, env, false);
            }

            ExprKind::Cast { expr: inner, .. } => {
                self.bc_expr(inner, env, consumed);
            }

            ExprKind::Group(inner) => {
                // Transparent wrapper: propagate consumed flag.
                self.bc_expr(inner, env, consumed);
            }
            // Forwarding a variadic parameter reads it.
            // Forwarding `...xs` hands owned elements to the callee (plan
            // item 49): the tail is moved (audit 2026-12-08: forwarding it
            // twice, or using it after, freed the elements twice).
            ExprKind::Spread(inner) => {
                let owned_elements = self.bc_annotated_type(inner).is_some_and(|ty| {
                    matches!(self.resolve_type_aliases(&ty), TypeKind::Slice { elem_ty }
                        if self.bc_is_move_type(&elem_ty.node))
                });
                self.bc_expr(inner, env, owned_elements)
            }

            // A module function used as a value (`refs.id`) is not a place.
            ExprKind::Field { .. }
                if self
                    .latest_annotation(expr.span)
                    .is_some_and(|annotation| annotation.resolved_fn.is_some()) => {}
            ExprKind::Field { object, name } => {
                // A place `root.a.b` of a partially moved local is readable
                // unless it overlaps a moved path.
                let place = field_place(expr);
                if let Some((root, path)) = &place
                    && let Some(var) = env.lookup(root)
                {
                    let prefix = format!("{path}.");
                    if let Some((moved, at)) = var.moved_fields.iter().find(|(moved, _)| {
                        moved == path || path.starts_with(&format!("{moved}."))
                    }) {
                        self.push_error(
                            expr.span,
                            "S10",
                            format!(
                                "use of moved field `{root}.{moved}` (moved at {})",
                                self.span_label(*at)
                            ),
                        );
                        return;
                    }
                    if let Some((moved, at)) =
                        var.moved_fields.iter().find(|(moved, _)| moved.starts_with(&prefix))
                    {
                        self.push_error(
                            expr.span,
                            "S10",
                            format!(
                                "use of partially moved field `{root}.{path}` (`{root}.{moved}` moved at {})",
                                self.span_label(*at)
                            ),
                        );
                        return;
                    }
                }
                // A destructor may move `self`'s fields out, once: record the
                // move so a later use or second move of the field is rejected.
                if consumed
                    && !self.is_unit_variant_constructor(object, name)
                    && self.bc_receiver_is_move_type(expr)
                    && env.allows_destructor_projection_move(expr)
                    && let Some((root, path)) = &place
                {
                    if let Some(var) = env.lookup_mut(root) {
                        var.moved_fields.push((path.clone(), expr.span));
                    }
                    return;
                }
                // `Enum.Variant` constructs a value; it is not a field place.
                if consumed
                    && !self.is_unit_variant_constructor(object, name)
                    && self.bc_receiver_is_move_type(expr)
                    && !env.allows_destructor_projection_move(expr)
                    && !env.allows_returned_receiver_field_move(expr)
                {
                    // A field of a by-value temporary (`take(mk().a)`,
                    // `P { .. }.b`): code generation destroys the other
                    // fields at the projection (plan C20i).
                    if place.is_none() && self.bc_moves_temporary_field(expr) {
                        self.bc_expr(object, env, true);
                        return;
                    }
                    if let Some((root, path)) = &place
                        && self.bc_can_move_field(root, self.bc_root_field(expr, env), env)
                        && self.bc_field_chain_movable(object)
                    {
                        // Place-level move: the local keeps its other fields.
                        if let Some(var) = env.lookup_mut(root) {
                            var.moved_fields.push((path.clone(), expr.span));
                        }
                        return;
                    }
                    if let Some((root, path)) = &place
                        && env.lookup(root).is_some_and(|var| {
                            var.ty.as_ref().is_some_and(|ty| {
                                matches!(self.resolve_type_aliases(ty), TypeKind::Ref { .. } | TypeKind::MutRef { .. })
                            })
                        })
                    {
                        let annotated = self.bc_annotated_type(expr);
                        let field_ty = annotated
                            .as_ref()
                            .map(|ty| ty.to_string())
                            .unwrap_or_else(|| "the field".to_string());
                        // Only a type parameter can be bounded with `Copy`.
                        let generic = annotated.as_ref().is_some_and(|ty| {
                            matches!(ty, TypeKind::Named { name, type_args } if type_args.is_empty()
                                && self.current_generic_params.iter().any(|scope| scope.contains(name)))
                        });
                        let remedy = if generic {
                            format!("bound it with `Copy`, or borrow it (`&{root}.{path}`)")
                        } else {
                            format!("borrow it (`&{root}.{path}`) or copy its contents; a field cannot be moved out of a borrowed value")
                        };
                        self.push_error(
                            expr.span,
                            "S10",
                            format!(
                                "cannot move `{root}.{path}` out of a reference: `{field_ty}` is not `Copy`; {remedy}"
                            ),
                        );
                        return;
                    }
                    if let Some((root, path)) = &place
                        && let Some(owner) = env.lookup(root).and_then(|var| env.hook_parts.get(&var.binding))
                    {
                        self.push_error(
                            expr.span,
                            "S10",
                            format!(
                                "cannot move `{root}.{path}` out of `{owner}`, which has a `free` hook: the hook destroys the whole value; borrow `{root}.{path}` or clone it"
                            ),
                        );
                        return;
                    }
                    // The type check already names the owner's `free` hook.
                    if self.errors.iter().any(|error| error.code == "S10" && error.span == expr.span) {
                        return;
                    }
                    if let Some((root, path)) = &place
                        && env.lookup(root).is_some()
                    {
                        self.push_error(
                            expr.span,
                            "S10",
                            format!(
                                "cannot move `{root}.{path}` here: a field moves out of a local struct only outside loops that do not declare it, while neither the local nor that field is borrowed, and when its type has no `free` hook (a by-value `self` of the type's own method may move its fields)"
                            ),
                        );
                        return;
                    }
                    self.bc_reject_partial_move(expr);
                }
                if let Some((root, _)) = &place
                    && env.lookup(root).is_some_and(|var| !var.moved_fields.is_empty())
                {
                    // Reading another field of a partially moved local.
                    return;
                }
                self.bc_expr_with_field_access(object, name, env);
            }

            ExprKind::Index { object, indices } => {
                self.bc_check_contiguous_element_value_read(expr, object);
                // D-048: `arr[k]` of a local fixed array with a literal index
                // is a place like a field; a moved element has a moved bit.
                let element = self.bc_constant_element(object, indices, env);
                if let Some((root, path)) = &element
                    && let Some((moved, at)) = env
                        .lookup(root)
                        .and_then(|var| var.moved_fields.iter().find(|(moved, _)| moved == path).cloned())
                {
                    self.push_error(
                        expr.span,
                        "S10",
                        format!("use of moved element `{root}{moved}` (moved at {})", self.span_label(at)),
                    );
                    return;
                }
                if consumed
                    && self.bc_receiver_is_move_type(expr)
                    && self.bc_is_builtin_index_projection(object)
                    && !env.allows_destructor_projection_move(expr)
                    && !self.bc_is_fixed_array_temporary(object)
                {
                    if let Some((root, path)) = &element
                        && self.bc_can_move_element(root, indices, env)
                    {
                        if let Some(var) = env.lookup_mut(root) {
                            var.moved_fields.push((path.clone(), expr.span));
                        }
                        return;
                    }
                    self.bc_reject_partial_move(expr);
                }
                // Reading another element of a partially moved array (a
                // runtime index might name the moved one).
                if let ExprKind::Ident(root) = &strip_groups(object).node
                    && let Some((moved, at)) = env.lookup(root).and_then(|var| var.moved_fields.first().cloned())
                {
                    if element.is_none() {
                        self.push_error(
                            expr.span,
                            "S10",
                            format!(
                                "use of partially moved array `{root}` (element `{root}{moved}` moved at {}): index it with a literal or assign the element again",
                                self.span_label(at)
                            ),
                        );
                    }
                    self.bc_index_operands(expr, indices, env);
                    return;
                }
                let saved = env.field_access;
                env.field_access = match &strip_groups(object).node {
                    ExprKind::Ident(root) => self.bc_element_bit(env, root, indices),
                    _ => None,
                };
                self.bc_expr(object, env, false);
                env.enter_observation_scope();
                self.bc_loan_observation(object, env);
                env.field_access = saved;
                self.bc_index_operands(expr, indices, env);
                env.exit_scope();
            }

            ExprKind::ArrayLit(elems) => {
                // Array construction consumes each element; views and
                // references in it make the array a holder (D-038 item 3),
                // checked where it is bound, stored or returned.
                let operands: Vec<&Expr> = elems.iter().collect();
                self.bc_reject_aliased_carried_capabilities(&operands, false, env);
                // Like call arguments, an element's view keeps its owner
                // borrowed while the later elements are evaluated
                // (`[s.as_str(), f(reset(&s!))]`, plan C20bd).
                env.enter_scope();
                for elem in elems {
                    let consumed = !self.bc_is_exclusive_capability(elem);
                    self.bc_expr(elem, env, consumed);
                    self.bc_loan_view_argument(elem, env);
                }
                env.exit_scope();
            }

            ExprKind::Match { scrutinee, arms } => {
                // Scrutinee is consumed (matched/destructured). A `&T!`
                // capability (`match r` with `r: &E!`) is reborrowed instead
                // when the match yields no reference or view: each arm
                // binding holding one freezes it like `const x: &T! = r`
                // (plan C20bv: a second `match r` was a use of moved value).
                let reborrowed_scrutinee = arms.iter().all(|arm| self.bc_reborrows_scrutinee(scrutinee, arm));
                let before_scrutinee = env.loan_snapshot();
                self.bc_expr(scrutinee, env, !reborrowed_scrutinee);
                env.enter_observation_scope();
                let obs_depth = env.scopes.len() - 1;
                self.bc_loan_observation(scrutinee, env);
                // Each arm body is checked in an independent clone; then merge.
                let base_env = env.clone();
                // A temporary scrutinee carrying exclusive capabilities
                // (`match Some(arr_of(&w!))`, `match Some(p)`) hands them to
                // the arm bindings: their roots stay exclusively borrowed in
                // every arm (review 2026-12-09).
                let carried = if is_place_expr(scrutinee) {
                    BTreeSet::new()
                } else {
                    self.bc_exclusive_roots(&[scrutinee.as_ref()], &base_env)
                };
                let (top_expr_span, live_after_match) = self
                    .bc_stmt_liveness
                    .last()
                    .cloned()
                    .unwrap_or_default();
                let is_top_level_match = top_expr_span == Some(expr.span);
                let mut arm_states: Vec<MoveEnv> = Vec::new();
                for arm in arms {
                    let mut arm_env = self.bc_match_arm_env(scrutinee, arms, arm, &base_env);
                    let depth = arm_env.scopes.len() - 1;
                    for root in &carried {
                        arm_env.extend_holder_loan(root, true, scrutinee.span, depth);
                    }
                    if reborrowed_scrutinee {
                        for name in pattern_all_bindings(&arm.pattern) {
                            let holds = arm_env.lookup(&name).is_some_and(|var| {
                                var.ty.as_ref().is_none_or(|ty| {
                                    let ty = self.resolve_type_aliases(ty);
                                    self.bc_is_view_value(&ty)
                                        || matches!(ty, TypeKind::Ref { .. } | TypeKind::MutRef { .. })
                                        || self.bc_may_hold_borrowed_views(&ty)
                                })
                            });
                            // Roots resolved before the arm's bindings: one may
                            // shadow the scrutinee (`A(ref r)` of `match r`).
                            if holds && let Some(depth) = arm_env.binding_depth(&name) {
                                let exclusive = arm_env.lookup(&name).and_then(|var| var.ty.as_ref()).is_some_and(|ty| {
                                    matches!(self.resolve_type_aliases(ty), TypeKind::MutRef { .. })
                                });
                                for root in self.bc_exclusive_roots(&[scrutinee.as_ref()], &base_env) {
                                    if exclusive {
                                        arm_env.reborrow_freezes.insert(root.binding);
                                    }
                                    arm_env.extend_holder_loan(&root, exclusive, scrutinee.span, depth);
                                }
                            }
                        }
                    }
                    // Guard expression is checked in the arm's scope (bindings available).
                    // A guard runs before the arm is chosen: when it fails,
                    // later arms (or the code after the match) still use what
                    // it would have moved, the pattern's bindings included.
                    if let Some(guard) = &arm.guard {
                        let before = arm_env.moved_places();
                        let before_guard_loans = arm_env.loan_snapshot();
                        // A guard only inspects the matched place: the later
                        // arms still read it (plan C20gj: `e if reset(&v!) ==
                        // 1` replaced `v` before `e: e.x` copied it). It stays
                        // shared-borrowed while the guard runs.
                        // A scalar, a view or a reference is snapshotted by
                        // value; only a place holding storage is guarded.
                        let guarded_place = matches!(
                            strip_casts(scrutinee).node,
                            ExprKind::Ident(_)
                                | ExprKind::Field { .. }
                                | ExprKind::Index { .. }
                                | ExprKind::Unary { op: UnaryOpKind::Deref, .. }
                                | ExprKind::Match { .. }
                        );
                        let guarded = guarded_place
                            && self.bc_annotated_type(scrutinee).is_some_and(|ty| {
                                let ty = self.resolve_type_aliases(&ty);
                                !is_primitive_scalar(&ty)
                                    && !self.bc_is_string_view(&ty)
                                    && !matches!(ty, TypeKind::Ref { .. } | TypeKind::MutRef { .. } | TypeKind::RawPtr { .. })
                            });
                        let guarded_roots = if guarded {
                            self.bc_scrutinee_roots(scrutinee, &base_env)
                        } else {
                            Vec::new()
                        };
                        // The loan covers the matched field only (`match w.b`
                        // leaves `w.a` writable). A guard that keeps a view of
                        // the root (`k if save(&keep!, w.s.as_str())`) leaves
                        // the loan in place for its holder (batch 5 review:
                        // restoring the earlier loan dropped it, so `keep`
                        // read the replaced `w.s`).
                        let mut saved_loans = Vec::new();
                        for root in &guarded_roots {
                            let holders = arm_env.holders_of(root.binding);
                            let Some(variable) = arm_env.root_mut(root) else {
                                continue;
                            };
                            let saved = variable.shared_borrow;
                            variable.shared_borrow = Some(match saved {
                                Some(mut loan) => {
                                    loan.join_field(root.field);
                                    loan
                                }
                                None => Loan { field: root.field, ..Loan::whole(scrutinee.span, depth) },
                            });
                            saved_loans.push((root, saved, holders));
                        }
                        self.bc_expr(guard, &mut arm_env, false);
                        for (root, saved, holders) in saved_loans {
                            // The guard's new holders keep borrowed only the
                            // fields they view (batch 5 review round 2: a
                            // view of `w.s` kept the matched `w.v` borrowed
                            // after the match).
                            let viewed: Vec<Option<u64>> = arm_env
                                .holders_of(root.binding)
                                .iter()
                                .flat_map(|(holder, origins)| {
                                    let before = holders.get(holder);
                                    origins.iter().filter(move |origin| before.is_none_or(|before| !before.contains(*origin)))
                                })
                                .filter_map(|origin| origin.storage_root().map(|held| held.field))
                                .collect();
                            if let Some(variable) = arm_env.root_mut(root) {
                                let mut retained = saved;
                                if let Some(joined) = variable.shared_borrow {
                                    for field in viewed {
                                        match &mut retained {
                                            Some(loan) => loan.join_field(field),
                                            None => retained = Some(Loan { field, ..joined }),
                                        }
                                    }
                                }
                                variable.shared_borrow = retained;
                            }
                        }
                        // Track any holders that acquired loans in `guard`
                        // (e.g. `None if save_true(&keep!, v):`) before
                        // releasing the scrutinee's loan (review of C20dm).
                        let mut guard_live = live_after_match.clone();
                        let mut arm_used = Vec::new();
                        super::typecheck::collect_expr_identifiers(&arm.expr, &mut arm_used);
                        guard_live.extend(arm_used);
                        let guard_stmt = Spanned {
                            node: StmtKind::ExprStmt(guard.clone()),
                            span: guard.span,
                        };
                        self.bc_track_loan_holders(
                            &guard_stmt,
                            &guard_live,
                            &guard_live,
                            &before_guard_loans,
                            depth,
                            &mut arm_env,
                        );
                        for ((binding, place), at) in arm_env.moved_places() {
                            if !before.contains_key(&(binding, place.clone())) {
                                self.push_error(at, "S10", format!(
                                    "cannot move `{place}` in a match guard: when the guard fails, later arms and the code after the match still use it; borrow it in the guard and move it in the arm's result"
                                ));
                            }
                        }
                    }
                    // Plan C20dm: once an arm has matched (after any guard) and
                    // binds no view or reference from the scrutinee, release
                    // the scrutinee's observation loan and any dead scrutinee
                    // temporary/local loan so the arm can mutate the owner
                    // (`match first(&a) { Some(r): .., None: a.push(..) }`).
                    let binds_view = pattern_all_bindings(&arm.pattern).iter().any(|name| {
                        arm_env.lookup(name).is_some_and(|var| {
                            var.ty.as_ref().is_none_or(|ty| {
                                let ty = self.resolve_type_aliases(ty);
                                self.bc_is_view_value(&ty)
                                    || matches!(ty, TypeKind::Ref { .. } | TypeKind::MutRef { .. })
                                    || self.bc_may_hold_borrowed_views(&ty)
                            })
                        })
                    });
                    if !binds_view {
                        arm_env.clear_pending_storage_from(obs_depth);
                        if !is_place_expr(scrutinee) {
                            let fresh_shared: Vec<(BindingId, bool)> = arm_env
                                .loan_snapshot()
                                .into_keys()
                                .filter(|key| {
                                    !key.1
                                        && !before_scrutinee.contains_key(key)
                                        && !arm_env.any_view_origin_names(key.0)
                                })
                                .collect();
                            for key in fresh_shared {
                                arm_env.end_loan(key);
                            }
                        } else if is_top_level_match
                            && let ExprKind::Ident(scrut_name) = &strip_groups(scrutinee).node
                        {
                            let mut arm_live = live_after_match.clone();
                            let mut used = Vec::new();
                            super::typecheck::collect_expr_identifiers(&arm.expr, &mut used);
                            arm_live.extend(used);
                            let min_depth = arm_env.capture_boundary.unwrap_or(1);
                            if !arm_live.contains(scrut_name)
                                && let Some(scrut_depth) = arm_env.binding_depth(scrut_name)
                                && scrut_depth >= min_depth
                                && let Some(binding) = arm_env.scopes[scrut_depth]
                                    .get(scrut_name)
                                    .map(|var| var.binding)
                            {
                                arm_env.forget_holder(binding);
                                if let Some(var) = arm_env.scopes[scrut_depth].get_mut(scrut_name) {
                                    var.view_origins.clear();
                                }
                            }
                        }
                    }
                    // An assignment arm yields nothing (plan C20bi): its value
                    // stays with its target.
                    let arm_consumed = consumed && !crate::parser::ast::is_assignment_arm(&arm.expr);
                    self.bc_expr(&arm.expr, &mut arm_env, arm_consumed);
                    if self.discarded_match_span != Some((expr.span.start, expr.span.end)) {
                        self.bc_reject_view_of_arm_binding(arm, &arm_env);
                    }
                    arm_env.exit_scope();
                    env.apply_branch_moves(&arm_env);
                    arm_states.push(arm_env);
                }
                // When some arm always runs, an owner moved before the match
                // that every arm assigns again is valid after it, as after an
                // `if` with an `else` (plan C20bi).
                if self.bc_match_always_runs_an_arm(scrutinee, arms) {
                    let states: Vec<&MoveEnv> = arm_states.iter().collect();
                    env.reinit_where_all(&states);
                }
                env.exit_scope();
            }

            // Placeholders of a string literal (D-020 interpolation and format
            // templates) read their values: moved or uninitialized owners
            // must be rejected there too.
            ExprKind::Literal(crate::parser::ast::Literal::String(_)) => {
                if let Some(expanded) =
                    crate::parser::format::expand_format_call_args(std::slice::from_ref(expr))
                {
                    // All placeholders are evaluated before the text is
                    // built: a placeholder keeps what it reads (its owner,
                    // or the owner of its view) borrowed while the later
                    // ones run (`"{s.as_str()}{s.clear()}"`, `"{s}{take(s)}"`,
                    // plan C20bd), as the arguments of `println("{}", ..)`.
                    // A format call's template passes those values to the
                    // call, so they stay borrowed in the call's scope until
                    // it returns: `println("{s} {}", take(s))` moves `s`
                    // while its text is pending (plan C20ec).
                    let template = self
                        .format_template_literals
                        .contains(&(expr.span.start, expr.span.end));
                    if !template {
                        env.enter_observation_scope();
                    }
                    for argument in &expanded.args {
                        self.bc_expr(argument, env, false);
                        self.bc_loan_observation(argument, env);
                        self.bc_apply_implicit_call(argument, "to_string", &[argument], env);
                    }
                    if !template {
                        env.exit_scope();
                    }
                }
            }
            ExprKind::Literal(_) => {}

            ExprKind::StructInit { fields, .. } => {
                let operands: Vec<&Expr> = fields.iter().map(|(_, value)| value).collect();
                self.bc_reject_aliased_carried_capabilities(&operands, false, env);
                // Fields run in written order, including move effects (D-049).
                // D-037: a view in a field makes the aggregate a view value
                // (`bc_view_origins` unions the fields); where it is bound,
                // returned or stored decides, like for a `str`.
                // A field's view keeps its owner borrowed while the later
                // fields are evaluated (`W { a: s.as_str(), n: take(s) }`,
                // plan C20bd).
                env.enter_scope();
                for (_, fval) in fields {
                    // An exclusive capability stored in a field is reborrowed:
                    // the holder keeps its root exclusively borrowed instead.
                    let consumed = !self.bc_is_exclusive_capability(fval);
                    self.bc_expr(fval, env, consumed);
                    self.bc_loan_view_argument(fval, env);
                }
                env.exit_scope();
            }

            // `r?` moves the payload out of `r` whatever uses the result
            // (`r?.len()` freed it and left `r` owning it, so a second `r?`
            // or the drop of `r` read freed memory).
            ExprKind::Try { expr: inner } => {
                self.bc_expr(inner, env, true);
            }

            ExprKind::Closure { params, body, .. } => {
                let (parameter_types, void_result) = match self.bc_annotated_type(expr) {
                    Some(TypeKind::Fn { params, return_ty }) => {
                        let void = matches!(self.resolve_type_aliases(&return_ty.node), TypeKind::Void);
                        (params, void)
                    }
                    _ => (Vec::new(), false),
                };
                let mut closure_env = env.clone();
                closure_env.capture_boundary = Some(closure_env.scopes.len());
                let mut mentioned = Vec::new();
                super::typecheck::collect_expr_identifiers(body, &mut mentioned);
                closure_env.closure_captures = mentioned.into_iter().collect();
                closure_env.capture_once = matches!(expr.node, ExprKind::Closure { once: true, .. });
                closure_env.enter_scope();
                for (index, name) in params.iter().enumerate() {
                    let ty = parameter_types.get(index).map(|ty| ty.node.clone());
                    closure_env.declare(name.clone(), ty.clone(), expr.span, index);
                    if let Some(ty) = &ty {
                        let origins = self.bc_parameter_origins(name, ty, index, true, &closure_env);
                        if !origins.is_empty() {
                            closure_env.set_view_origins(name, origins);
                        }
                    }
                }
                // An owned field that cannot hold a borrowed view moves out
                // of a by-value parameter with what it owns (`|p| p.name`,
                // plan C20bj), as `ret o.name` does (plan C34).
                let owned_field = matches!(strip_groups(body).node, ExprKind::Field { .. })
                    && self
                        .bc_annotated_type(body)
                        .is_some_and(|ty| !self.bc_may_hold_borrowed_views(&ty));
                if !void_result && !owned_field {
                    self.bc_reject_closure_result_escape(body, &closure_env);
                }
                // A `void` closure discards its body's value (`|v| p.s = v`
                // is an assignment statement, not a move out of `p.s`).
                self.bc_stmt_liveness.push((None, BTreeSet::new()));
                self.bc_expr(body, &mut closure_env, !void_result);
                self.bc_stmt_liveness.pop();
                closure_env.exit_scope();
                {
                    // A closure moves its owned captures out of the creating
                    // scope (D-023 В14Г); its environment owns them.
                    let mut names = Vec::new();
                    super::typecheck::collect_expr_identifiers(body, &mut names);
                    // D-036: a closure value may reach another thread
                    // (`thread.spawn`, returned or passed on), so everything
                    // it captures must be transferable. A bare raw pointer is
                    // the author's `unsafe` responsibility where it is used.
                    let mut reported = BTreeSet::new();
                    for name in &names {
                        // Borrows (`&T`, views, also inside aggregates such
                        // as `struct A { r: &i32 }`) are checked where a
                        // closure crosses a thread (D-036); only owned
                        // non-`Transfer` values block.
                        let borrow_only = |ty: &TypeKind| {
                            let borrowed = |ty: &TypeKind| {
                                matches!(
                                    self.resolve_type_aliases(ty),
                                    TypeKind::RawPtr { .. } | TypeKind::Ref { .. } | TypeKind::Str | TypeKind::Slice { .. }
                                )
                            };
                            borrowed(ty)
                                || matches!(self.resolve_type_aliases(ty), TypeKind::Named { name, type_args }
                                    if matches!(name.as_str(), "Option" | "Result")
                                        && type_args.iter().all(|argument| {
                                            borrowed(&argument.node) || self.is_transferable_type(&argument.node)
                                        }))
                        };
                        // A `qo` argument bound before the spawn was checked
                        // where it is bound, by the stricter `qo` rule.
                        let blocked = !params.contains(name)
                            && !crate::parser::ast::is_qo_argument_name(name)
                            && env.lookup(name).and_then(|var| var.ty.as_ref()).is_some_and(|ty| {
                                !self.is_transferable_apart_from_borrows(ty) && !borrow_only(ty)
                            });
                        if blocked && reported.insert(name.clone()) {
                            self.push_error(
                                expr.span,
                                "S10",
                                format!(
                                    "a closure cannot capture `{name}`: its type is not `Transfer` (a `@thread_local` type, a trait object or a type holding raw pointers), and closures may run on another thread"
                                ),
                            );
                        }
                    }
                    for name in names {
                        if params.contains(&name) {
                            continue;
                        }
                        let owned = env.lookup(&name).and_then(|var| var.ty.as_ref()).is_some_and(
                            |ty| {
                                crate::runtime_layout::runtime_move_kind(
                                    &self.resolve_type_aliases(ty),
                                ) == crate::runtime_layout::MoveKind::Owned
                                    && self.bc_is_move_type(ty)
                            },
                        );
                        if owned {
                            // Capturing moves the whole value: a field moved
                            // out of it earlier makes that a partial-move use.
                            if let Some((field, moved_at)) = env
                                .lookup(&name)
                                .and_then(|var| var.moved_fields.first().cloned())
                            {
                                self.push_error(
                                    expr.span,
                                    "S10",
                                    format!(
                                        "cannot capture partially moved value '{name}' ({} moved at {})",
                                        if field.starts_with('[') { format!("element `{name}{field}`") } else { format!("field `{field}`") },
                                        self.span_label(moved_at)
                                    ),
                                );
                            }
                            // Capturing a `free` hook's receiver moves it into
                            // the closure, whose drop would run the hook again
                            // (plan C20d).
                            if env.destructor_receiver.as_deref() == Some(name.as_str()) {
                                self.push_error(
                                    expr.span,
                                    "S10",
                                    format!(
                                        "a closure cannot capture `{name}` in its own `free` hook: dropping the closure would run the hook again; move the needed fields into locals first"
                                    ),
                                );
                            }
                            if let Some(owner) = env
                                .lookup(&name)
                                .and_then(|var| env.hook_parts.get(&var.binding))
                            {
                                self.push_error(
                                    expr.span,
                                    "S10",
                                    format!(
                                        "a closure cannot capture `{name}`: it is a part of `{owner}`, which has a `free` hook and is destroyed whole; clone it into a local first"
                                    ),
                                );
                            }
                            env.mark_moved(&name, expr.span);
                        }
                    }
                }
            }
        }
    }

    fn bc_annotated_type(&self, expr: &Expr) -> Option<TypeKind> {
        self.retention_annotation(expr)
            .and_then(|annotation| annotation.ty.clone())
            .map(|ty| self.bc_specialized(ty))
    }

    /// `ty`, written in the template being rechecked, with the concrete
    /// arguments of its specialization substituted all at once
    /// (`validate_borrow_specializations`). Only types read from the
    /// template (annotations, declared parameter and binding types) pass
    /// through here, once: a concrete argument named like another template
    /// parameter (`apply[B, i32]` of `apply[A, B]`) is not substituted again.
    pub(super) fn bc_specialized(&self, ty: TypeKind) -> TypeKind {
        if self.borrow_specialization.is_empty() {
            ty
        } else {
            super::typecheck::substitute_type_kind(&ty, &self.borrow_specialization)
        }
    }

    pub(super) fn bc_is_enum_constructor(&self, expr: &Expr, variant: &str) -> bool {
        if self.bc_resolved_call_name(expr).is_some_and(|name| {
            self.resolve_symbol(name)
                .is_some_and(|symbol| !matches!(symbol.ty, Some(TypeKind::Error)))
        }) {
            return false;
        }
        let Some(TypeKind::Named { name, .. }) = self
            .bc_annotated_type(expr)
            .map(|ty| self.resolve_type_aliases(&ty))
        else {
            return false;
        };
        self.enums
            .get(&name)
            .is_some_and(|info| info.variants.contains_key(variant))
    }

    fn bc_resolved_direct_call(&self, expr: &Expr) -> bool {
        self.bc_resolved_call_name(expr).is_some_and(|name| {
            self.ownership_signature_index
                .get(name)
                .is_some_and(|summary| summary.direct_call_eligible)
        })
    }

    /// A call through a `fn` value whose closed targets are all eligible
    /// source functions is checked like a direct call: argument loans end
    /// with the call, and what outlives it (result retention, stores) comes
    /// from the composed target summaries.
    fn bc_indirect_direct_call(&self, expr: &Expr) -> bool {
        matches!(expr.node, ExprKind::Call { .. })
            && self.bc_indirect_targets(expr).is_some_and(|(callees, _)| {
                callees.iter().all(|callee| {
                    self.ownership_signature_index
                        .get(callee)
                        .is_some_and(|summary| summary.direct_call_eligible)
                })
            })
    }

    /// Preserve each lexical argument's capability identity while executing
    /// the declaration-slot schedule shared with type checking and emission.
    fn bc_argument_schedule<'a>(&self, call: &'a Expr) -> Vec<(usize, Option<&'a str>, &'a Expr)> {
        let (args, named_args) = match &call.node {
            ExprKind::Call {
                args, named_args, ..
            }
            | ExprKind::MethodCall {
                args, named_args, ..
            } => (args, named_args),
            _ => return Vec::new(),
        };
        // Arguments run in written order, named ones included (asks.txt
        // В57 -> А, plan C20dz), as code generation and the ownership flow
        // run them.
        let mut schedule = args
            .iter()
            .enumerate()
            .map(|(index, arg)| (index, None, arg))
            .chain(
                named_args
                    .iter()
                    .map(|(name, arg)| (args.len(), Some(name.as_str()), arg)),
            )
            .collect::<Vec<_>>();
        // Two-phase exclusive arguments (audit 2026-12-07): `&x!` is only
        // reserved while the other arguments run, so they may read `x`
        // (`add(&x!, x)`); it is checked and loaned after them, where a loan
        // another argument passes into the call, or a move, conflicts.
        schedule.sort_by_key(|(_, _, argument)| {
            matches!(strip_groups(argument).node, ExprKind::Unary { op: UnaryOpKind::RefMut, .. })
        });
        schedule
    }

    fn bc_call_argument(&mut self, argument: &Expr, effect: CallArgumentEffect, env: &mut MoveEnv) {
        // Reborrowing an exclusive reference variable (`wr(q)` with
        // `q: &P!`) for an exclusive parameter conflicts with live loans of
        // `q` itself (`const r = &q.a;`), like `&q!` would.
        if effect == CallArgumentEffect::ExclusiveBorrow
            && self.bc_is_exclusive_capability(argument)
            && let ExprKind::Ident(name) = &projection_base(argument).node
            && let Some(variable) = env.lookup(name)
        {
            let field = self.bc_root_field(argument, env);
            if let Some(loan) = variable
                .shared_borrow
                .or(variable.exclusive_borrow)
                .filter(|loan| loan.overlaps(field))
            {
                self.push_error(
                    argument.span,
                    "S10",
                    format!(
                        "cannot pass `{name}` as an exclusive reference while it is borrowed (borrowed at {})",
                        self.loan_label(loan.at)
                    ),
                );
            } else {
                self.bc_reject_exclusive_capability_write(argument, env);
            }
        }
        match effect {
            CallArgumentEffect::Consume => {
                self.bc_reject_moved_holder_capability(argument, env);
                self.bc_reject_reserved_capability(argument, env);
                self.bc_expr(argument, env, true)
            }
            // Explicit `&value` / `&value!` expressions already create the
            // call-scoped loan while they are evaluated. Existing reference
            // capabilities are reborrowed for this call, never moved or made
            // into a second independent loan here.
            CallArgumentEffect::SharedBorrow | CallArgumentEffect::ExclusiveBorrow => {
                self.bc_expr(argument, env, false);
                if effect == CallArgumentEffect::SharedBorrow
                    && self.bc_annotated_type(argument).is_some_and(|ty| {
                        self.is_checked_owned_string(&self.resolve_type_aliases(&ty))
                    })
                {
                    self.bc_mark_shared_receiver_loan(argument, env, argument.span);
                }
            }
        }
        self.bc_loan_view_argument(argument, env);
    }

    fn bc_is_display_variadic_call(&self, call: &Expr) -> bool {
        self.bc_resolved_call_name(call)
            .is_some_and(|name| self.bc_is_display_variadic(name))
            || self.bc_static_display_target(call).is_some()
    }

    fn bc_is_display_variadic(&self, name: &str) -> bool {
        self.resolve_symbol(name).is_some_and(|symbol| {
            symbol.variadic
                && symbol
                    .attributes
                    .iter()
                    .any(|attribute| attribute == "str_variadic")
        })
    }

    /// The `...: Display` function a type-qualified call (`L.mk("{}", x)`)
    /// names; such a call has no resolved target of its own (plan C20hf).
    fn bc_static_display_target(&self, call: &Expr) -> Option<&str> {
        if self.bc_resolved_call_name(call).is_some() || !matches!(call.node, ExprKind::MethodCall { .. }) {
            return None;
        }
        self.retention_resolved_target(call).filter(|name| self.bc_is_display_variadic(name))
    }

    fn bc_call_argument_effect(
        &self,
        call: &Expr,
        positional_index: usize,
        named_argument: Option<&str>,
    ) -> CallArgumentEffect {
        // A bare variant constructor (`Has(p)`) reborrows a `&T!` payload.
        if let ExprKind::Call { callee, args, .. } = &call.node
            && matches!(&callee.node, ExprKind::Ident(variant) if self.bc_is_enum_constructor(call, variant))
            && named_argument.is_none()
            && args.get(positional_index).is_some_and(|argument| self.bc_is_exclusive_capability(argument))
        {
            return CallArgumentEffect::ExclusiveBorrow;
        }
        // A type-qualified call passes every parameter as an argument, a
        // receiver included.
        let qualified = self.bc_static_display_target(call);
        let Some(resolved) = qualified.or_else(|| self.bc_resolved_call_name(call)) else {
            return self.bc_indirect_argument_effect(call, positional_index, named_argument);
        };
        if let Some(symbol) = self.resolve_symbol(resolved)
            && self.bc_is_display_variadic(resolved)
            && named_argument.is_none()
            && positional_index
                + symbol.params.len().saturating_sub(
                    self.fn_param_names
                        .get(resolved)
                        .filter(|_| qualified.is_none())
                        .map_or(symbol.params.len(), Vec::len),
                )
                >= symbol.params.len().saturating_sub(1)
        {
            return CallArgumentEffect::SharedBorrow;
        }
        let parameter_names = self.fn_param_names.get(resolved);
        let parameter_index = match named_argument {
            Some(name) => parameter_names
                .and_then(|names| names.iter().position(|candidate| candidate == name)),
            None => Some(positional_index),
        };
        // A reference parameter reborrows its argument whatever the callee's
        // summary (audit 2026-12-08: `fst(p)` with `p: &T!` and
        // `fn fst(a: &T) &U` moved `p`).
        let by_reference = |kind: &TypeKind| match self.resolve_type_aliases(kind) {
            TypeKind::Ref { .. } => Some(CallArgumentEffect::SharedBorrow),
            TypeKind::MutRef { .. } => Some(CallArgumentEffect::ExclusiveBorrow),
            _ => None,
        };
        let declared = parameter_index
            .and_then(|index| self.resolve_symbol(resolved)?.params.get(index).cloned())
            .and_then(|kind| by_reference(&kind));
        let Some(summary) = self.ownership_signature_index.get(resolved) else {
            return declared.unwrap_or(CallArgumentEffect::Consume);
        };
        if !summary.direct_call_eligible {
            return declared.unwrap_or(CallArgumentEffect::Consume);
        }
        let Some(parameter_index) = parameter_index else {
            return CallArgumentEffect::Consume;
        };
        match summary.parameters.get(parameter_index) {
            Some(OwnershipCapability::SharedBorrow) => CallArgumentEffect::SharedBorrow,
            Some(OwnershipCapability::ExclusiveBorrow) => CallArgumentEffect::ExclusiveBorrow,
            _ => CallArgumentEffect::Consume,
        }
    }

    /// The effect every closed target of an eligible indirect call agrees on
    /// for a positional argument; `Consume` when they differ or are unknown.
    fn bc_indirect_argument_effect(
        &self,
        call: &Expr,
        positional_index: usize,
        named_argument: Option<&str>,
    ) -> CallArgumentEffect {
        // As for a direct call, a reference parameter of the `fn` value's
        // type reborrows its argument (plan C20ca: `f(s)` with
        // `f: fn(&String!) usize` moved `s: &String!`).
        if named_argument.is_none()
            && let ExprKind::Call { callee, .. } = &call.node
            && let Some(TypeKind::Fn { params, .. }) =
                self.bc_annotated_type(callee).map(|ty| self.resolve_type_aliases(&ty))
            && let Some(parameter) = params.get(positional_index)
        {
            match self.resolve_type_aliases(&parameter.node) {
                TypeKind::Ref { .. } => return CallArgumentEffect::SharedBorrow,
                TypeKind::MutRef { .. } => return CallArgumentEffect::ExclusiveBorrow,
                _ => {}
            }
        }
        if named_argument.is_some() || !self.bc_indirect_direct_call(call) {
            return CallArgumentEffect::Consume;
        }
        let Some((callees, _)) = self.bc_indirect_targets(call) else {
            return CallArgumentEffect::Consume;
        };
        let effect = |callee: &String| match self
            .ownership_signature_index
            .get(callee)
            .and_then(|summary| summary.parameters.get(positional_index))
        {
            Some(OwnershipCapability::SharedBorrow) => CallArgumentEffect::SharedBorrow,
            Some(OwnershipCapability::ExclusiveBorrow) => CallArgumentEffect::ExclusiveBorrow,
            _ => CallArgumentEffect::Consume,
        };
        let mut effects = callees.iter().map(effect);
        let first = effects.next().unwrap_or(CallArgumentEffect::Consume);
        if effects.all(|other| other == first) { first } else { CallArgumentEffect::Consume }
    }

    fn bc_resolved_call_name(&self, expr: &Expr) -> Option<&str> {
        self.retention_annotation(expr)
            .and_then(|annotation| annotation.declared_fn())
            .or_else(|| self.bc_specialized_bound_call(expr))
    }

    /// In a specialization recheck, a call through a trait bound
    /// (`p.pick(a, b)`, `c[0]` with `C: Index[..]`) has no resolved target
    /// in the template; with the receiver's concrete type substituted it is
    /// that type's implementation (`Chooser.pick`, `Own.index`), whose
    /// summaries apply as in the hand-written concrete program (plan C20bx).
    pub(super) fn bc_specialized_bound_call(&self, expr: &Expr) -> Option<&str> {
        if self.borrow_specialization.is_empty() {
            return None;
        }
        let (object, method) = match &expr.node {
            ExprKind::MethodCall { object, method, .. } => (object, method.as_str()),
            ExprKind::Index { object, .. } => (object, "index"),
            _ => return None,
        };
        let receiver = match self.resolve_type_aliases(&self.bc_annotated_type(object)?) {
            TypeKind::Ref { inner } | TypeKind::MutRef { inner } => self.resolve_type_aliases(&inner.node),
            other => other,
        };
        let TypeKind::Named { name, .. } = receiver else {
            return None;
        };
        let target = format!("{name}.{method}");
        self.ownership_signature_index
            .get_key_value(&target)
            .map(|(key, _)| key.as_str())
    }

    fn bc_has_explicit_shared_receiver(&self, expr: &Expr) -> bool {
        self.bc_resolved_call_name(expr)
            .is_some_and(|name| self.explicit_shared_receiver_methods.contains(name))
    }

    /// Views stored through `target` (a mutated receiver or exclusive address
    /// argument) make its root local depend on their owners: `items`,
    /// `h.items`, `self.items` and `*slot` all store into their root.
    /// A call storing through `&r!` where `r` is itself a reference or a
    /// view variable writes `r`'s own slot (C18 re-audit 2026-12-22: `fn
    /// set(p: &RS!, v: &String) { *p = v; }` left `r` pointing at a dead
    /// `y`): what is stored must outlive `r`, and `r` may now refer to it
    /// (a weak update: `r` may also keep its old referents).
    fn bc_store_into_reference_slot(&mut self, argument: &Expr, origins: &BTreeSet<ViewOrigin>, env: &mut MoveEnv) -> bool {
        let is_slot = |analyzer: &Self, ty: Option<&TypeKind>| {
            ty.is_some_and(|ty| {
                matches!(analyzer.resolve_type_aliases(ty), TypeKind::Ref { .. } | TypeKind::MutRef { .. } | TypeKind::Str)
            })
        };
        // `&r!` itself: the store lands only in `r`'s slot.
        if let ExprKind::Unary { op: UnaryOpKind::RefMut, expr: place } = &strip_groups(argument).node
            && let ExprKind::Ident(name) = &strip_groups(place).node
            && let Some(root) = env.owner_root(name)
            && is_slot(self, env.lookup(name).and_then(|var| var.ty.as_ref()))
        {
            let name = name.clone();
            self.bc_store_into_slot(&root, &name, argument, origins, env);
            return true;
        }
        // A capability to `r`'s slot carried by a computed argument
        // (`id(&r!)`, `if c { &r! } else { &r2! }`, `W { p: &r! }`, review
        // of the C18 fix): the store may land in any of those slots, and the
        // ordinary store path still runs for the rest.
        // So is a place holding such a capability (`const pp = &sv!;
        // setv(pp, v)`, review round 3).
        let slot_capability = self.bc_annotated_type(argument).is_some_and(|ty| {
            matches!(self.resolve_type_aliases(&ty), TypeKind::MutRef { inner }
                if is_slot(self, Some(&inner.node)))
        });
        if slot_capability
            || !matches!(
                strip_groups(argument).node,
                ExprKind::Ident(_) | ExprKind::Field { .. } | ExprKind::Index { .. } | ExprKind::Unary { .. }
            )
        {
            let mut roots = self.bc_exclusive_roots(&[argument], env);
            if slot_capability {
                roots.extend(self.bc_view_origins(argument, env).iter().filter_map(ViewOrigin::storage_root).cloned());
                // The exclusive loans the capability's holder holds (`pp` of
                // `const pp = &sv!` has no origins: a `str` slot lends
                // itself only through the loan).
                if let ExprKind::Ident(name) = &projection_base(argument).node
                    && let Some(holder) = env.lookup(name).map(|var| var.binding)
                {
                    roots.extend(env.exclusively_lent_to(holder));
                }
            }
            // In a loop the capability's state describes only the first
            // pass (`pp = &sv!` later in the body; review round 4): any
            // reference or `str` variable in scope may be the slot.
            if env.loop_depth > 0 {
                // Only a type that has room for such a capability (`&HS!` of
                // `HS { r: &W }` has none).
                let argument_ty = self.bc_annotated_type(argument);
                let texts = argument_ty.as_ref().is_none_or(|ty| self.type_may_contain_query(ty, TypeQuery::TextSlot));
                let references = argument_ty.as_ref().is_none_or(|ty| self.bc_may_hold_reference_slot(ty));
                roots.extend(env.variables().into_iter().filter(|root| {
                    env.root(root).and_then(|var| var.ty.as_ref()).is_some_and(|ty| {
                        is_slot(self, Some(ty)) && if self.bc_is_text(ty) { texts } else { references }
                    })
                }));
            }
            let slots: Vec<OwnerRoot> = roots
                .into_iter()
                .filter(|root| root.field.is_none() && is_slot(self, env.root(root).and_then(|var| var.ty.as_ref())))
                .collect();
            for root in slots {
                let name = root.name.clone();
                self.bc_store_into_slot(&root, &name, argument, origins, env);
            }
        }
        false
    }

    fn bc_store_into_slot(
        &mut self,
        slot: &OwnerRoot,
        name: &str,
        argument: &Expr,
        origins: &BTreeSet<ViewOrigin>,
        env: &mut MoveEnv,
    ) {
        let Some(variable) = env.root(slot) else {
            return;
        };
        // The slot keeps what a source variable refers to, not that
        // variable's own slot, unless its type can address one; a `str` never
        // addresses a variable that holds text (plan C20jh).
        let mut origins = self.bc_without_reference_slots(origins.clone(), variable.ty.as_ref(), env);
        if variable.ty.as_ref().is_some_and(|ty| self.bc_is_text(ty)) {
            origins = self.bc_text_origins(origins, env);
        }
        let binding = variable.binding;
        let slot_depth = slot.scope_depth;
        let parameter_slot = variable
            .view_origins
            .iter()
            .any(|origin| matches!(origin, ViewOrigin::Parameter { .. }));
        for origin in &origins {
            match origin {
                ViewOrigin::Temporary | ViewOrigin::UnverifiedCall => {
                    self.push_error(
                        argument.span,
                        "S10",
                        format!("this call may store a temporary or unverified view into `{name}`, which would outlive it"),
                    );
                    return;
                }
                ViewOrigin::Owner(owner) if owner.scope_depth > slot_depth || (parameter_slot && owner.binding != binding) => {
                    self.push_error(
                        argument.span,
                        "S10",
                        format!("this call may store a view of or reference to `{}` into `{name}`, which would outlive it", owner.name),
                    );
                    return;
                }
                _ => {}
            }
        }
        for root in origins.iter().filter_map(ViewOrigin::storage_root) {
            let exclusive = env.root(root).is_some_and(|var| var.exclusive_borrow.is_some());
            self.bc_stored_loans.insert((root.binding, (binding, name.to_string())));
            env.extend_holder_loan(root, false, argument.span, slot_depth);
            if exclusive {
                env.extend_holder_loan(root, true, argument.span, slot_depth);
            }
        }
        if let Some(variable) = env.root_mut(slot) {
            variable.view_origins.extend(origins.iter().cloned());
            variable.field_origins = None;
        }
    }

    /// Apply the callee's `param_view_stores` summary: the views reachable
    /// from a source argument (for `&owner`, the owner itself) are stored
    /// through the target argument.
    fn bc_apply_param_view_stores(&mut self, call: &Expr, env: &mut MoveEnv) {
        // An indirect call applies every closed target's summaries (D-037
        // item 4); a direct call its callee's.
        let (callees, slots) = match self.bc_indirect_targets(call) {
            Some((callees, slots)) => (callees, slots),
            None => {
                if let Some((stores, captured, slots)) = self.bc_open_trait_call_stores(call) {
                    self.bc_apply_stores(call, &stores, &slots, &captured, env);
                    return;
                }
                let Some(callee) = self.bc_resolved_call_name(call).map(str::to_string) else {
                    return;
                };
                let Some(slots) = self.ownership_call_argument_slots(call, &callee) else {
                    return;
                };
                (vec![callee], slots)
            }
        };
        for callee in callees {
            self.bc_apply_view_store_summary(call, &callee, &slots, env);
        }
    }

    /// Whether `bc_apply_param_view_stores` applies complete store summaries
    /// for `call`: it is a direct call, or a call through a `fn` value with
    /// closed targets, whose callees' effects are fully described (D-031:
    /// no unsafe, foreign or variadic code that could store untracked) and
    /// whose bodies are not generic templates (a template's summary misses a
    /// store of a `T` that holds views: `fn put[T](slot: &T!, v: T)`).
    fn bc_call_has_store_summaries(&self, call: &Expr) -> bool {
        let concrete = |callee: &str| {
            self.ownership_signature_index
                .get(callee)
                .is_some_and(|summary| !summary.generic_template)
        };
        let direct = match &call.node {
            ExprKind::MethodCall { object, .. } => !self.bc_is_dynamic_receiver(object) && self.bc_resolved_direct_call(call),
            _ => self.bc_resolved_direct_call(call),
        };
        let direct = direct
            && self.bc_resolved_call_name(call).is_some_and(|callee| {
                concrete(callee) && self.ownership_call_argument_slots(call, callee).is_some()
            });
        direct
            || (self.bc_indirect_direct_call(call)
                && self
                    .bc_indirect_targets(call)
                    .is_some_and(|(callees, _)| callees.iter().all(|callee| concrete(callee))))
    }

    fn bc_apply_view_store_summary(&mut self, call: &Expr, callee: &str, slots: &[Vec<&Expr>], env: &mut MoveEnv) {
        let Some(stores) = self
            .param_view_stores
            .get(callee)
            .cloned()
            .or_else(|| self.certified_borrows(callee).map(|borrows| borrows.stores))
        else {
            return;
        };
        let captured = self
            .param_exclusive_captures
            .get(callee)
            .cloned()
            .or_else(|| self.certified_borrows(callee).map(|borrows| borrows.captured))
            .unwrap_or_default();
        let stores: Vec<(usize, usize)> = stores.into_iter().collect();
        self.bc_apply_stores(call, &stores, slots, &captured, env);
    }

    /// Store what each source slot's arguments reach through each target
    /// slot's arguments; `captured` source slots also hand over their
    /// exclusive capability.
    fn bc_apply_stores(
        &mut self,
        call: &Expr,
        stores: &[(usize, usize)],
        slots: &[Vec<&Expr>],
        captured: &BTreeSet<usize>,
        env: &mut MoveEnv,
    ) {
        for &(target_slot, source_slot) in stores {
            let (Some(targets), Some(sources)) = (slots.get(target_slot), slots.get(source_slot)) else {
                continue;
            };
            if target_slot == source_slot {
                for argument in targets {
                    self.bc_apply_holder_store(argument, None, env);
                }
                continue;
            }
            // Every target retains only `str` views and the source is `&v` of
            // a `v` owning no text: what the callee stores points where `v`'s
            // views point, never into `v`, as for a `str` result (C20bk;
            // plan C20cn: `a.push(*b.get_ref(0))` tied `a` to `b`).
            let text_only_targets = !captured.contains(&source_slot)
                && targets.iter().all(|target| {
                    let referent = match &strip_groups(target).node {
                        ExprKind::Unary { op: UnaryOpKind::Ref | UnaryOpKind::RefMut, expr: place } => {
                            self.bc_annotated_type(place)
                        }
                        _ => self.bc_annotated_type(target).map(|ty| match self.resolve_type_aliases(&ty) {
                            TypeKind::Ref { inner } | TypeKind::MutRef { inner } => inner.node,
                            other => other,
                        }),
                    };
                    referent.is_some_and(|ty| self.bc_holds_only_text_views(&ty))
                        || matches!(&strip_groups(target).node,
                            ExprKind::Unary { op: UnaryOpKind::Ref | UnaryOpKind::RefMut, expr: place }
                                if self.bc_is_literal_text(place, env))
                });
            let origins: BTreeSet<ViewOrigin> = sources
                .iter()
                .flat_map(|source| {
                    if text_only_targets
                        && !self.bc_is_implicit_receiver_borrow(call, source)
                        && let ExprKind::Unary { op: UnaryOpKind::Ref | UnaryOpKind::RefMut, expr: inner } =
                            &strip_groups(source).node
                        && self.bc_annotated_type(inner).is_some_and(|ty| {
                            // A reference variable (`&r` of `r = &s`) lends
                            // its referent, which its own origins omit
                            // (review of C20cn: `out.push((*r).as_str())`).
                            (!matches!(self.resolve_type_aliases(&ty), TypeKind::Ref { .. } | TypeKind::MutRef { .. })
                                || self.bc_is_literal_text(inner, env))
                                && !self.bc_may_own_text(&ty)
                        })
                    {
                        return self.bc_view_origins(inner, env);
                    }
                    let mut origins = self.bc_referent_view_origins(source, env);
                    // `d.reg(&out!)` lends `d` itself, like `P.reg(&d, ..)`
                    // (plan C20x: a view of `self` stored into `out`).
                    if self.bc_is_implicit_receiver_borrow(call, source) {
                        origins.extend(self.bc_owner_origins(source, env));
                        if !text_only_targets {
                            origins.extend(self.bc_lent_storage_origin(source, env));
                        }
                    }
                    origins
                })
                .collect();
            for target in targets {
                let place = match &target.node {
                    ExprKind::Unary { op: UnaryOpKind::RefMut | UnaryOpKind::Ref, expr: place } => place,
                    _ => *target,
                };
                if !self.bc_store_into_reference_slot(target, &origins, env) {
                    self.bc_record_stored_views(place, origins.clone(), sources, env);
                }
                // The callee keeps the source's exclusive capability in the
                // target (`steal(&w!, &v!)` storing `w.r` into `v`).
                if captured.contains(&source_slot)
                    && let Some(target_root) = projection_root_ident(place)
                {
                    let depth = env.binding_depth(target_root).unwrap_or(0);
                    for source in sources {
                        let source = match &source.node {
                            ExprKind::Unary { op: UnaryOpKind::RefMut | UnaryOpKind::Ref, expr: inner } => inner.as_ref(),
                            _ => *source,
                        };
                        if let ExprKind::Ident(name) = &projection_base(source).node
                            && let Some(owner) = env.owner_root(name)
                        {
                            env.extend_holder_loan(&owner, true, call.span, depth);
                        }
                    }
                }
            }
        }
    }

    /// A call without store summaries may store what an argument holds
    /// through the exclusive references that the same argument holds. A value
    /// of an unbounded type parameter is only moved: the callee cannot look
    /// into it (`a.push(H { r: &c!, v: t })`).
    fn bc_apply_unknown_holder_stores(&mut self, call: &Expr, arguments: &[&Expr], env: &mut MoveEnv) {
        if self.bc_open_trait_call_stores(call).is_some() {
            return;
        }
        let declared: Option<Vec<(Vec<&Expr>, TypeKind)>> = self.bc_resolved_call_name(call).and_then(|callee| {
            let slots = self.ownership_call_argument_slots(call, callee)?;
            let symbol = self.resolve_symbol(callee)?;
            (slots.len() == symbol.params.len()).then(|| slots.into_iter().zip(symbol.params.iter().cloned()).collect())
        });
        let Some(declared) = declared else {
            for argument in arguments {
                self.bc_apply_holder_store(argument, None, env);
            }
            return;
        };
        let opaque: Vec<String> = self
            .bc_resolved_call_name(call)
            .map(|callee| {
                let bounds = self.bounds_of_callable(callee);
                let Some(symbol) = self.resolve_symbol(callee) else {
                    return Vec::new();
                };
                // Unless the callee can hand the value on: to an `f: fn(T)
                // void`, or to a method of another parameter (`F: Eat[T]`;
                // batch 25 review).
                let handed_on = |name: &String| {
                    bounds.iter().any(|(_, bound)| bound.contains('[')) || symbol.params.iter().any(|ty| self.bc_calls_with_parameter(ty, name))
                };
                symbol
                    .generic_params
                    .iter()
                    .filter(|name| !bounds.iter().any(|(param, bound)| param == *name && bound != "Copy"))
                    .filter(|name| !handed_on(name))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        for (arguments, ty) in declared {
            let targets = self.bc_held_exclusive_targets(&self.bc_through_reference(&ty), &opaque);
            for argument in arguments {
                self.bc_apply_holder_store(argument, Some(targets), env);
            }
        }
    }

    /// Whether a value of `ty` is a function that takes the type parameter
    /// `parameter`, or may hold one.
    fn bc_calls_with_parameter(&self, ty: &TypeKind, parameter: &str) -> bool {
        self.bc_leads_to_function_of(ty, &[parameter.to_string()])
    }

    /// The referent of a reference type, or the type itself.
    fn bc_through_reference(&self, ty: &TypeKind) -> TypeKind {
        match self.resolve_type_aliases(ty) {
            TypeKind::Ref { inner } | TypeKind::MutRef { inner } => self.resolve_type_aliases(&inner.node),
            other => other,
        }
    }

    /// What the exclusive references held by the current function's
    /// parameter `slot` may keep.
    fn bc_parameter_held_targets(&self, slot: usize) -> HeldTargets {
        self.current_function
            .last()
            .and_then(|callable| self.resolve_symbol(callable))
            .and_then(|symbol| symbol.params.get(slot).cloned())
            .map_or(HeldTargets::Views, |ty| self.bc_held_exclusive_targets(&self.bc_through_reference(&ty), &[]))
    }

    /// `ty` with a number for each type parameter of the current body: a
    /// template checks `T` as a value that borrows nothing, and its
    /// specializations are checked with the types it stands for.
    fn bc_without_type_parameters(&self, ty: &TypeKind) -> TypeKind {
        let numbers: HashMap<String, TypeKind> =
            self.current_generic_params.iter().flatten().map(|name| (name.clone(), TypeKind::Int64)).collect();
        if numbers.is_empty() { ty.clone() } else { super::typecheck::substitute_type_kind(ty, &numbers) }
    }

    /// The callee stores what `argument` holds through the exclusive
    /// references that `argument` holds (`fn st(h: H) { *h.r = h.v; }`): each
    /// variable they lead to may keep it (batch 24 review). `targets`: what
    /// those references may keep, when the callee's declaration says so.
    fn bc_apply_holder_store(&mut self, argument: &Expr, targets: Option<HeldTargets>, env: &mut MoveEnv) {
        // What a type parameter of this body stands for is checked in its
        // specializations.
        let parameters: Vec<String> = self.current_generic_params.iter().flatten().cloned().collect();
        let own = self
            .bc_annotated_type(argument)
            .map_or(HeldTargets::Views, |ty| self.bc_held_exclusive_targets(&self.bc_through_reference(&ty), &parameters));
        let targets = match targets {
            Some(HeldTargets::Nothing) => return,
            _ => own,
        };
        if targets == HeldTargets::Nothing {
            return;
        }
        let mut place = strip_casts(argument);
        while let ExprKind::Unary { op: UnaryOpKind::Ref | UnaryOpKind::RefMut, expr: inner } = &place.node {
            place = strip_casts(inner);
        }
        let mut origins = self.bc_referent_view_origins(argument, env);
        origins.extend(self.bc_borrowed_argument_origins(place, env));
        // The variables under the held references, through other holders.
        let mut reached = self.bc_exclusive_roots(&[place], env);
        let mut pending: Vec<OwnerRoot> = origins.iter().filter_map(|origin| origin.storage_root().cloned()).collect();
        pending.extend(reached.iter().cloned());
        let mut seen = BTreeSet::new();
        while let Some(root) = pending.pop() {
            if !seen.insert(root.binding) {
                continue;
            }
            let Some(variable) = env.root(&root) else {
                continue;
            };
            let held: Vec<OwnerRoot> = variable.view_origins.iter().filter_map(|origin| origin.storage_root().cloned()).collect();
            // The loan of a variable that this call reads last has ended
            // already (`const q = &c!; st(H { r: q, v: t })`).
            if variable.ty.as_ref().is_some_and(|ty| matches!(self.resolve_type_aliases(ty), TypeKind::MutRef { .. })) {
                reached.extend(held.iter().filter(|root| env.root(root).is_some_and(|held| held.shared_borrow.is_none())).cloned());
            }
            pending.extend(held);
            pending.extend(env.exclusively_lent_to(root.binding));
            // In a loop the state describes the first pass only (see
            // `bc_store_into_reference_slot`).
            if env.loop_depth > 0
                && variable.ty.as_ref().is_some_and(|ty| {
                    matches!(self.resolve_type_aliases(ty), TypeKind::MutRef { inner }
                        if matches!(self.resolve_type_aliases(&inner.node), TypeKind::Str))
                })
            {
                pending.extend(env.variables().into_iter().filter(|root| {
                    env.root(root)
                        .and_then(|variable| variable.ty.as_ref())
                        .is_some_and(|ty| matches!(self.resolve_type_aliases(ty), TypeKind::Str))
                }));
            }
            if variable.exclusive_borrow.is_some()
                || (env.loop_depth > 0
                    && variable.ty.as_ref().is_some_and(|ty| matches!(self.resolve_type_aliases(ty), TypeKind::Str)))
            {
                reached.insert(root);
            }
        }
        if targets == HeldTargets::Texts {
            origins = self.bc_text_origins(origins, env);
        }
        // A parameter that holds such references leads out of this call.
        let slots: Vec<usize> = origins
            .iter()
            .filter_map(|origin| match origin {
                ViewOrigin::Parameter { slot, closure: false, .. } => Some(*slot),
                _ => None,
            })
            .collect();
        for &target in &slots {
            // Also when the parameter is the reference itself (`H { r: r, v:
            // v }` of `r: &str!`).
            let takes_none = self
                .current_function
                .last()
                .and_then(|callable| self.resolve_symbol(callable))
                .and_then(|symbol| symbol.params.get(target).cloned())
                .is_some_and(|ty| self.bc_held_exclusive_targets(&ty, &[]) == HeldTargets::Nothing);
            if takes_none {
                continue;
            }
            if let Some(origin) = origins.iter().find(|origin| match origin {
                ViewOrigin::Owner(owner) => reached.iter().all(|root| root.binding != owner.binding),
                ViewOrigin::Temporary | ViewOrigin::UnverifiedCall => true,
                ViewOrigin::Parameter { .. } => false,
            }) {
                let what = match origin {
                    ViewOrigin::Owner(owner) => format!("a view of or reference to `{}`", owner.name),
                    _ => "a temporary or unverified view".to_string(),
                };
                self.push_error(
                    argument.span,
                    "S10",
                    format!("this call may store {what} through a reference that a parameter holds, which would outlive it"),
                );
                return;
            }
            if let Some(callable) = self.current_function.last().cloned() {
                self.param_view_stores
                    .entry(callable)
                    .or_default()
                    .extend(slots.iter().map(|source| (target, *source)));
            }
        }
        let holders = reached.clone();
        for root in reached {
            let Some(ty) = env.root(&root).and_then(|variable| variable.ty.clone()) else {
                continue;
            };
            // The variable itself is what an exclusive reference to a text or
            // to a reference replaces.
            let slot = match self.resolve_type_aliases(&ty) {
                TypeKind::Str => true,
                TypeKind::Ref { .. } => true,
                TypeKind::MutRef { .. } => env.root(&root).is_some_and(|variable| variable.exclusive_borrow.is_some()),
                _ => false,
            };
            let referent = self.bc_without_type_parameters(&self.bc_through_reference(&ty));
            if !slot && !self.bc_may_hold_borrowed_views(&referent) {
                continue;
            }
            let (own_views, stored): (BTreeSet<ViewOrigin>, BTreeSet<ViewOrigin>) = origins
                .iter()
                .cloned()
                .partition(|origin| origin.storage_root().is_some_and(|held| held.binding == root.binding));
            if !own_views.is_empty() && !slot && self.bc_holder_views_its_target(argument, &root, env) {
                self.bc_reject_view_of_its_holder(&root.name, argument.span);
                return;
            }
            if stored.is_empty() {
                continue;
            }
            if slot {
                self.bc_store_into_slot(&root, &root.name, argument, &stored, env);
            }
            if !self.bc_is_text(&ty) {
                let captures = self.bc_reaches_exclusive_reference(&if slot { ty } else { self.bc_through_reference(&ty) });
                let captured: BTreeSet<OwnerRoot> = holders
                    .iter()
                    .filter(|held| captures && held.binding != root.binding)
                    .cloned()
                    .collect();
                self.bc_record_stored_views_at(&root.name, argument.span, stored, &captured, true, env);
            }
        }
    }

    /// Whether a view that `holder` holds beside an exclusive reference into
    /// `root` may lie in the storage of `root` (`H { r: &w.a!, v: w.s.as_str()
    /// }`), not only where a field of `root` points (`v: w.b`).
    fn bc_holder_views_its_target(&self, holder: &Expr, root: &OwnerRoot, env: &MoveEnv) -> bool {
        match &strip_casts(holder).node {
            ExprKind::Unary { op: UnaryOpKind::RefMut, expr: place } | ExprKind::Unary { op: UnaryOpKind::Ref, expr: place }
                if !matches!(&projection_base(place).node, ExprKind::Ident(name)
                    if env.lookup(name).is_some_and(|variable| variable.binding == root.binding)) =>
            {
                self.bc_holder_views_its_target(place, root, env)
            }
            ExprKind::Unary { op: UnaryOpKind::RefMut, .. } => false,
            ExprKind::StructInit { fields, .. } => {
                fields.iter().any(|(_, value)| self.bc_holder_views_its_target(value, root, env))
            }
            ExprKind::ArrayLit(elements) => elements.iter().any(|value| self.bc_holder_views_its_target(value, root, env)),
            ExprKind::Call { callee, args, named_args, .. }
                if named_args.is_empty()
                    && matches!(&callee.node, ExprKind::Ident(name) if matches!(name.as_str(), "Some" | "Ok" | "Err")) =>
            {
                args.iter().any(|value| self.bc_holder_views_its_target(value, root, env))
            }
            ExprKind::Ident(name) => {
                env.lookup(name).is_none_or(|variable| {
                    variable.views_targets.contains(&root.binding)
                        // A variable without such a reference holds only what
                        // it views (`const t = w.s.as_str(); H { r: &w.a!, v: t }`).
                        || variable.ty.as_ref().is_some_and(|ty| {
                            self.bc_held_exclusive_targets(ty, &[]) == HeldTargets::Nothing
                        }) && variable.binding != root.binding
                            && variable
                                .view_origins
                                .iter()
                                .any(|origin| origin.storage_root().is_some_and(|held| held.binding == root.binding))
                            && self.bc_may_view_storage_of(holder, root, env)
                })
            }
            _ => {
                self.bc_view_origins(holder, env)
                    .iter()
                    .chain(self.bc_borrowed_argument_origins(holder, env).iter())
                    .any(|origin| origin.storage_root().is_some_and(|held| held.binding == root.binding))
                    && self.bc_may_view_storage_of(holder, root, env)
            }
        }
    }

    /// See `OwnedVar::views_targets`, for a variable that takes `value`.
    fn bc_viewed_targets(&self, value: &Expr, env: &MoveEnv) -> BTreeSet<BindingId> {
        if self.bc_annotated_type(value).is_none_or(|ty| {
            self.bc_held_exclusive_targets(&self.bc_through_reference(&ty), &[]) == HeldTargets::Nothing
        }) {
            return BTreeSet::new();
        }
        // What a holder that `value` names views (`const p = &h`).
        let mut names = Vec::new();
        super::typecheck::collect_expr_identifiers(value, &mut names);
        let known: BTreeSet<BindingId> = names
            .iter()
            .filter_map(|name| env.lookup(name))
            .flat_map(|variable| variable.views_targets.iter().copied())
            .collect();
        self.bc_exclusive_roots(&[value], env)
            .into_iter()
            .chain(self.bc_view_origins(value, env).iter().filter_map(|origin| origin.storage_root().cloned()))
            .chain(env.variables().into_iter().filter(|root| known.contains(&root.binding)))
            .filter(|root| self.bc_holder_views_its_target(value, root, env))
            .map(|root| root.binding)
            .collect()
    }

    /// The same for `value` stored into a field of `holder`, whose references
    /// were taken before.
    fn bc_added_view_targets(&self, holder: &str, value: &Expr, env: &MoveEnv) -> BTreeSet<BindingId> {
        let Some(variable) = env.lookup(holder) else {
            return BTreeSet::new();
        };
        if variable.ty.as_ref().is_none_or(|ty| self.bc_held_exclusive_targets(ty, &[]) == HeldTargets::Nothing) {
            return BTreeSet::new();
        }
        variable
            .view_origins
            .iter()
            .chain(self.bc_view_origins(value, env).iter())
            .filter_map(|origin| origin.storage_root().cloned())
            .chain(env.exclusively_lent_to(variable.binding))
            .filter(|root| root.binding != variable.binding && self.bc_holder_views_its_target(value, root, env))
            .map(|root| root.binding)
            .collect()
    }

    /// `h.r.push(h.v)`, `*h.r = h.v` of a parameter `h`: the callers must know
    /// that what `h` holds is stored through a reference that `h` holds.
    fn bc_note_holder_store(&mut self, name: &str, origins: &BTreeSet<ViewOrigin>, env: &MoveEnv) {
        let slot_of = |origin: &ViewOrigin| match origin {
            ViewOrigin::Parameter { slot, closure: false, .. } => Some(*slot),
            _ => None,
        };
        let stored: BTreeSet<usize> = origins.iter().filter_map(slot_of).collect();
        let slots: Vec<usize> = env
            .lookup(name)
            .into_iter()
            .flat_map(|variable| variable.view_origins.iter().filter_map(slot_of))
            .filter(|slot| stored.contains(slot))
            .collect();
        for slot in slots {
            if self.bc_parameter_held_targets(slot) != HeldTargets::Nothing
                && let Some(callable) = self.current_function.last().cloned()
            {
                self.param_view_stores.entry(callable).or_default().insert((slot, slot));
            }
        }
    }

    /// An exclusive capability passed as an argument (`p`, `w.r`) is reborrowed
    /// for the call; no other operand of the same call may reach its root
    /// (`both(w.r, w.r)`, `both(w.r, &w)`), or the callee would hold two
    /// aliases of an exclusive referent.
    fn bc_reject_aliased_exclusive_arguments(&mut self, arguments: &[&Expr], exclusive_slots: &[bool]) {
        for (position, argument) in arguments.iter().enumerate() {
            if !exclusive_slots.get(position).copied().unwrap_or(false) || !self.bc_is_exclusive_capability(argument) {
                continue;
            }
            let ExprKind::Ident(root) = &projection_base(argument).node else {
                continue;
            };
            // `w.r` (an exclusive field) is disjoint from other fields of
            // `w` (`w.r.push(w.n)`): no other reference reaches its referent.
            let first_field = first_field_of(argument, root);
            let aliased = arguments.iter().enumerate().any(|(other, operand)| {
                let mut names = Vec::new();
                match first_field {
                    Some(field) => {
                        let mut masked = (*operand).clone();
                        crate::parser::visit::MutVisitor::visit_expr(&mut MaskOtherFields { root, keep: field }, &mut masked);
                        super::typecheck::collect_expr_identifiers(&masked, &mut names);
                    }
                    None => super::typecheck::collect_expr_identifiers(operand, &mut names),
                }
                other != position && names.iter().any(|name| name == root) && !self.bc_only_reads_a_scalar(operand)
            });
            if aliased {
                self.push_error(
                    argument.span,
                    "S10",
                    format!("cannot pass the exclusive reference `{root}` together with another use of `{root}` in the same call"),
                );
            }
        }
    }

    /// An operand that reads a number or `bool` and changes nothing (`p.n +
    /// 1`, `p.len()`): it is evaluated before the call starts and leaves no
    /// alias, so `p.set(p.n + 1)` is the two-phase borrow of `p`.
    fn bc_only_reads_a_scalar(&self, operand: &Expr) -> bool {
        self.bc_annotated_type(operand)
            .is_some_and(|ty| is_primitive_scalar(&self.resolve_type_aliases(&ty)))
            && self.bc_only_reads(operand)
    }

    fn bc_only_reads(&self, operand: &Expr) -> bool {
        match &operand.node {
            ExprKind::Literal(Literal::String(text)) => !text.contains('{'),
            ExprKind::Literal(_) | ExprKind::Ident(_) => true,
            ExprKind::Group(inner) | ExprKind::Cast { expr: inner, .. } | ExprKind::Field { object: inner, .. } => {
                self.bc_only_reads(inner)
            }
            ExprKind::Unary { op, expr: inner } => {
                matches!(op, UnaryOpKind::Neg | UnaryOpKind::Not | UnaryOpKind::Deref) && self.bc_only_reads(inner)
            }
            ExprKind::Binary { left, right, .. } => self.bc_only_reads(left) && self.bc_only_reads(right),
            ExprKind::Index { object, indices } => {
                self.bc_only_reads(object) && indices.iter().all(|index| self.bc_only_reads(index))
            }
            ExprKind::MethodCall { object, args, named_args, .. } => {
                self.bc_has_explicit_shared_receiver(operand)
                    && self.bc_only_reads(object)
                    && (args.iter().chain(named_args.iter().map(|(_, argument)| argument)))
                        .all(|argument| self.bc_only_reads_a_scalar(argument))
            }
            // A named function given numbers reaches no place of its caller.
            ExprKind::Call { args, named_args, .. } => {
                self.bc_resolved_direct_call(operand)
                    && (args.iter().chain(named_args.iter().map(|(_, argument)| argument)))
                        .all(|argument| self.bc_only_reads_a_scalar(argument))
            }
            _ => false,
        }
    }

    /// An operand that carries an exclusive capability inside a value (`W {
    /// r: p }`, `|| grow(p)`, `W { r: &a! }`) holds it while the other
    /// operands of the same call or literal are evaluated and used: none of
    /// them may reach its root (`both(|| grow(p), p.get_ref(0))`,
    /// `Q { w: W { r: p }, q: p }` would alias it; review 2026-12-09).
    /// Direct capability arguments of a call (`p`, `&a!`) are checked by
    /// `bc_reject_aliased_exclusive_arguments` and two-phase borrows.
    fn bc_reject_aliased_carried_capabilities(&mut self, operands: &[&Expr], direct_checked: bool, env: &MoveEnv) {
        for (position, operand) in operands.iter().enumerate() {
            let direct = matches!(strip_groups(operand).node, ExprKind::Unary { op: UnaryOpKind::RefMut, .. })
                || self.bc_is_exclusive_capability(operand) && !self.bc_reads_reference_from_temporary(operand);
            if direct_checked && direct {
                continue;
            }
            for root in self.bc_exclusive_roots(&[operand], env) {
                let aliased = operands.iter().enumerate().any(|(other, candidate)| {
                    let mut names = Vec::new();
                    super::typecheck::collect_expr_identifiers(candidate, &mut names);
                    // Operands run as written: a number read before the
                    // capability starts (`R { n: v.n, x: &v! }`) is a copy.
                    let read_before =
                        candidate.span.end <= operand.span.start && self.bc_only_reads_a_scalar(candidate);
                    other != position
                        && names.iter().any(|name| *name == root.name)
                        && !read_before
                        && !self.bc_borrows_other_fields(candidate, &root, env)
                });
                if aliased {
                    self.push_error(
                        operand.span,
                        "S10",
                        format!(
                            "this value holds the exclusive capability of `{0}`, so no other operand of the same expression may use `{0}`",
                            root.name
                        ),
                    );
                    return;
                }
            }
        }
    }

    /// Whether `operand` reaches `root` only by fields or elements beside the
    /// one `root` names (`two(idm(&q[0]!), idm(&q[1]!))`, `two(idm(&p.a!)?,
    /// &p.b)`).
    fn bc_borrows_other_fields(&self, operand: &Expr, root: &OwnerRoot, env: &MoveEnv) -> bool {
        let mut names = Vec::new();
        super::typecheck::collect_expr_identifiers(operand, &mut names);
        if names.iter().all(|name| *name != root.name) {
            return true;
        }
        match &operand.node {
            ExprKind::Group(inner)
            | ExprKind::Cast { expr: inner, .. }
            | ExprKind::Try { expr: inner }
            | ExprKind::Unary { expr: inner, .. } => self.bc_borrows_other_fields(inner, root, env),
            ExprKind::Field { object, .. } if !matches!(projection_base(operand).node, ExprKind::Ident(_)) => {
                self.bc_borrows_other_fields(object, root, env)
            }
            ExprKind::Field { .. } | ExprKind::Index { .. } => {
                names.len() == 1
                    && matches!(&projection_base(operand).node, ExprKind::Ident(_))
                    && matches!((root.field, self.bc_root_field(operand, env)), (Some(held), Some(other)) if held & other == 0)
            }
            ExprKind::Call { callee, args, named_args, .. } => {
                matches!(&callee.node, ExprKind::Ident(name) if *name != root.name)
                    && args
                        .iter()
                        .chain(named_args.iter().map(|(_, argument)| argument))
                        .all(|argument| self.bc_borrows_other_fields(argument, root, env))
            }
            ExprKind::MethodCall { object, args, named_args, .. } => std::iter::once(object.as_ref())
                .chain(args)
                .chain(named_args.iter().map(|(_, argument)| argument))
                .all(|argument| self.bc_borrows_other_fields(argument, root, env)),
            _ => false,
        }
    }

    /// Whether a `match` always runs one of its arms: an unguarded
    /// catch-all, an enum scrutinee (enum matches are exhaustive), or both
    /// unguarded `true` and `false` arms. A `void` scalar match may otherwise
    /// fall through.
    fn bc_match_always_runs_an_arm(&self, scrutinee: &Expr, arms: &[MatchArm]) -> bool {
        let unguarded = |arm: &&MatchArm| arm.guard.is_none();
        if arms
            .iter()
            .filter(unguarded)
            .any(|arm| matches!(arm.pattern.node, PatternKind::Wildcard | PatternKind::Bind(_) | PatternKind::RefBind(_)))
        {
            return true;
        }
        let scrutinee_ty = self.bc_annotated_type(scrutinee).map(|ty| match self.resolve_type_aliases(&ty) {
            TypeKind::Ref { inner } | TypeKind::MutRef { inner } => self.resolve_type_aliases(&inner.node),
            other => other,
        });
        match scrutinee_ty {
            Some(TypeKind::Named { name, .. }) => self.enums.contains_key(&name),
            Some(TypeKind::Bool) => [true, false].iter().all(|value| {
                arms.iter().filter(unguarded).any(|arm| {
                    matches!(&arm.pattern.node, PatternKind::Literal(LiteralValue::Bool(b)) if b == value)
                })
            }),
            _ => false,
        }
    }

    /// D-036: a function with a `Transfer` bound is a thread boundary
    /// (`thread.spawn`, `__qo_spawn`, `Channel`); an argument that holds
    /// borrows (a closure capturing a view or reference) cannot cross it.
    fn bc_reject_borrowed_thread_arguments(&mut self, call: &Expr, env: &MoveEnv) {
        let Some((label, crossing)) = self.bc_thread_crossing_arguments(call) else {
            return;
        };
        let current = self.current_function.last().cloned();
        for (slot, argument) in crossing {
            // A receiver taken by reference (`rr.go()` with `self: &R`) lends
            // the receiver's own storage.
            let lent_receiver = slot == 0
                && matches!(&call.node, ExprKind::MethodCall { object, .. }
                    if std::ptr::eq(argument, object.as_ref())
                        && !self.bc_has_consuming_receiver(call)
                        && !self.bc_is_safe_reference_expr(object));
            // Values that cannot hold borrows cross freely; a raw pointer
            // is its `unsafe` author's responsibility, as in closure captures.
            if !lent_receiver
                && self
                    .bc_annotated_type(argument)
                    .is_some_and(|ty| !self.bc_may_hold_borrowed_views(&ty))
            {
                continue;
            }
            let mut origins: BTreeSet<ViewOrigin> = self
                .bc_view_origins(argument, env)
                .into_iter()
                .chain(self.bc_borrowed_argument_origins(argument, env))
                .collect();
            if lent_receiver
                && let ExprKind::MethodCall { object, .. } = &call.node
            {
                origins.extend(self.bc_owner_origins(object, env));
            }
            let mut borrows = false;
            for origin in origins {
                match origin {
                    ViewOrigin::Temporary => {}
                    // A parameter's value: its callers' arguments are checked
                    // (not a closure's: calls through `fn` values are not).
                    ViewOrigin::Parameter { slot, closure: false, .. } if current.is_some() => {
                        self.param_thread_crossings
                            .entry(current.clone().expect("checked"))
                            .or_default()
                            .insert(slot);
                    }
                    _ => borrows = true,
                }
            }
            if borrows {
                self.push_error(
                    argument.span,
                    "S10",
                    format!("this value holds borrowed views or references and cannot cross a thread boundary through `{label}` (D-036)"),
                );
            }
        }
    }

    /// The arguments of `call` that may cross a thread boundary, with their
    /// parameter slots (the receiver is slot 0): the slots of a `Transfer`
    /// bounded callee, the recorded `param_thread_crossings` of a direct
    /// callee, or of every target of an indirect call (a closed `fn` value
    /// set). Calls through other `fn` values and trait dispatch send nothing
    /// that can hold borrows: such functions cannot become values
    /// (`bc_reject_crossing_function_values`) and such implementations are
    /// rejected (`bc_reject_crossing_trait_impls`).
    fn bc_thread_crossing_arguments<'e>(&self, call: &'e Expr) -> Option<(String, Vec<(usize, &'e Expr)>)> {
        let positional: Vec<Vec<&'e Expr>> = match &call.node {
            ExprKind::Call { args, named_args, .. } => args
                .iter()
                .chain(named_args.iter().map(|(_, argument)| argument))
                .map(|argument| vec![argument])
                .collect(),
            ExprKind::MethodCall { object, args, named_args, .. } => std::iter::once(object.as_ref())
                .chain(args.iter())
                .chain(named_args.iter().map(|(_, argument)| argument))
                .map(|argument| vec![argument])
                .collect(),
            _ => return None,
        };
        let flatten = |slots: Vec<Vec<&'e Expr>>, crossing: &dyn Fn(usize) -> bool| -> Vec<(usize, &'e Expr)> {
            slots
                .into_iter()
                .enumerate()
                .filter(|(slot, _)| crossing(*slot))
                .flat_map(|(slot, arguments)| arguments.into_iter().map(move |argument| (slot, argument)))
                .collect()
        };
        let union = |callees: &[String]| -> BTreeSet<usize> {
            callees.iter().flat_map(|callee| self.bc_callee_thread_crossings(callee)).collect()
        };
        if let Some((callees, slots)) = self.bc_indirect_targets(call) {
            let crossing = union(&callees);
            return Some(("a function value or trait object".to_string(), flatten(slots, &|slot| crossing.contains(&slot))));
        }
        // Trait dispatch (`dyn` receivers, trait-bounded generics) sends no
        // argument that can hold borrows: implementations that would are
        // rejected (`bc_reject_crossing_trait_impls`).
        if let ExprKind::MethodCall { object, .. } = &call.node
            && self.bc_is_dynamic_receiver(object)
        {
            return None;
        }
        let name = self
            .retention_resolved_target(call)
            .or_else(|| self.bc_resolved_call_name(call))
            .map(str::to_string);
        // A method of a trait (a generic receiver's bound): any implementation.
        let trait_method = match (&name, &call.node) {
            (Some(name), ExprKind::MethodCall { method, .. }) => name
                .split('<')
                .next()
                .and_then(|base| base.rsplit_once('.'))
                .filter(|(owner, _)| self.trait_method_signatures.contains_key(*owner))
                .map(|(owner, _)| (owner.to_string(), method.clone())),
            (None, ExprKind::MethodCall { object, method, .. }) => self.bc_bound_trait_for_method(object, method).map(|owner| (owner, method.clone())),
            _ => None,
        };
        if trait_method.is_some() {
            return None;
        }
        let name = name?;
        let crossing = self.bc_callee_thread_crossings(&name);
        if crossing.is_empty() {
            return None;
        }
        let base = name.split('<').next().unwrap_or(&name).to_string();
        let slots = self
            .ownership_call_argument_slots(call, &name)
            .or_else(|| self.ownership_call_argument_slots(call, &base))
            .unwrap_or_else(|| match &call.node {
                // Without a declaration, positional arguments; a method's
                // receiver is slot 0 only when it is passed as one.
                ExprKind::MethodCall { .. } if !self.retention_instance_receiver(call) => positional[1..].to_vec(),
                _ => positional,
            });
        Some((base, flatten(slots, &|slot| crossing.contains(&slot))))
    }

    /// The parameter slots of `callee` that may cross a thread boundary:
    /// its recorded crossings, plus the parameters whose type mentions a
    /// `Transfer`-bounded type parameter of the callee or its owner type
    /// (`send(self: &Channel[T], value: T)` sends `value`, not `self`).
    fn bc_callee_thread_crossings(&self, callee: &str) -> BTreeSet<usize> {
        let base = callee.split('<').next().unwrap_or(callee);
        let bounds = self.bounds_of_callable(base);
        let transfer: BTreeSet<&str> = bounds
            .iter()
            .filter(|(_, bound)| bound.rsplit('.').next() == Some("Transfer"))
            .map(|(parameter, _)| parameter.as_str())
            .collect();
        let mut crossing = self
            .param_thread_crossings
            .get(callee)
            .or_else(|| self.param_thread_crossings.get(base))
            .cloned()
            .unwrap_or_default();
        if !transfer.is_empty()
            && let Some(symbol) = self.resolve_symbol(base)
        {
            // The receiver is the container (`&Channel[T]`), not a payload.
            let receiver = symbol.params.len() > self.fn_param_names.get(base).map_or(symbol.params.len(), Vec::len);
            for (slot, ty) in symbol.params.iter().enumerate().skip(usize::from(receiver)) {
                if mentions_type_name(ty, &transfer) {
                    crossing.insert(slot);
                }
            }
        }
        crossing
    }

    /// A function whose parameter that can hold borrows reaches a thread
    /// boundary cannot become a `fn` value: calls through values are not
    /// checked for thread crossings (D-036, D-038 item 1).
    fn bc_reject_crossing_function_values(&mut self) {
        let mut errors = Vec::new();
        for (span, name) in &self.function_value_uses {
            let crossing = self.bc_callee_thread_crossings(name);
            let Some(symbol) = self.resolve_symbol(name) else {
                continue;
            };
            let names = self.fn_param_names.get(name);
            for slot in crossing {
                if symbol.params.get(slot).is_some_and(|ty| self.bc_may_hold_borrowed_views(ty)) {
                    let parameter = names
                        .and_then(|names| names.get(slot))
                        .map_or_else(|| format!("#{slot}"), |name| format!("`{name}`"));
                    errors.push((
                        *span,
                        format!(
                            "`{name}` sends its parameter {parameter} to another thread, so it cannot be used as a function value: calls through a value could pass borrowed data (D-036)"
                        ),
                    ));
                }
            }
        }
        let mut seen = BTreeSet::new();
        for (span, message) in errors {
            if seen.insert((span.start, span.end, message.clone())) {
                self.push_error(span, "S10", message);
            }
        }
    }

    /// An implementation (or default body) of a trait method cannot send a
    /// parameter that can hold borrows, or a receiver taken by reference, to
    /// another thread: calls through `dyn` values and trait-bounded generics
    /// (also inside QZI libraries, whose implementations come later) are not
    /// checked for thread crossings (D-036, D-038 item 1).
    fn bc_reject_crossing_trait_impls(&mut self) {
        let mut methods: BTreeSet<String> = BTreeSet::new();
        for (trait_name, signatures) in &self.trait_method_signatures {
            let short = trait_name.rsplit('.').next().unwrap_or(trait_name);
            for method in signatures.keys() {
                methods.insert(format!("{trait_name}.{method}"));
                for (type_name, traits) in &self.trait_impls {
                    if traits.contains(trait_name) || traits.contains(short) {
                        methods.insert(format!("{type_name}.{method}"));
                    }
                }
            }
        }
        let mut errors = Vec::new();
        for method in methods {
            let crossing = self.bc_callee_thread_crossings(&method);
            if crossing.is_empty() {
                continue;
            }
            let Some(symbol) = self.resolve_symbol(&method) else {
                continue;
            };
            if self.is_library_span(symbol.span) {
                continue;
            }
            let names = self.fn_param_names.get(&method);
            let receiver = symbol.params.len() > names.map_or(symbol.params.len(), Vec::len);
            for slot in crossing {
                let Some(ty) = symbol.params.get(slot) else {
                    continue;
                };
                let lent_receiver = receiver
                    && slot == 0
                    && matches!(self.resolve_type_aliases(ty), TypeKind::Ref { .. } | TypeKind::MutRef { .. });
                if !lent_receiver && !self.bc_may_hold_borrowed_views(ty) {
                    continue;
                }
                let parameter = if receiver && slot == 0 {
                    "`self`".to_string()
                } else {
                    names
                        .and_then(|names| names.get(slot - usize::from(receiver)))
                        .map_or_else(|| format!("#{slot}"), |name| format!("`{name}`"))
                };
                errors.push((
                    symbol.span,
                    format!(
                        "trait method `{method}` sends {parameter} to another thread: calls through `dyn` values and generics could pass borrowed data (D-036); take an owned, transferable value instead"
                    ),
                ));
            }
        }
        for (span, message) in errors {
            self.push_error(span, "S10", message);
        }
    }

    /// The trait bound of a generic receiver (`t: &T` with `T: Runner`)
    /// that declares `method`.
    fn bc_bound_trait_for_method(&self, object: &Expr, method: &str) -> Option<String> {
        let mut ty = self.resolve_type_aliases(&self.bc_annotated_type(object)?);
        while let TypeKind::Ref { inner } | TypeKind::MutRef { inner } = ty {
            ty = self.resolve_type_aliases(&inner.node);
        }
        let TypeKind::Named { name, type_args } = ty else {
            return None;
        };
        if !type_args.is_empty() {
            return None;
        }
        let current = self.current_function.last()?;
        self.generic_bounds
            .get(current)
            .into_iter()
            .flatten()
            .filter(|(parameter, _)| *parameter == name)
            // A generic trait bound (`S: Sink[str]`) names the trait `Sink`.
            .map(|(_, bound)| bound.split('[').next().unwrap_or(bound).to_string())
            .find(|bound| {
                let short = bound.rsplit('.').next().unwrap_or(bound);
                self.trait_method_signatures
                    .get(bound.as_str())
                    .or_else(|| self.trait_method_signatures.get(short))
                    .is_some_and(|methods| methods.contains_key(method))
            })
    }

    /// For each of `arguments`, whether the callee takes it as `&T!`.
    fn bc_exclusive_argument_slots(&self, call: &Expr, arguments: &[&Expr]) -> Vec<bool> {
        let schedule = self.bc_argument_schedule(call);
        arguments
            .iter()
            .map(|argument| {
                schedule.iter().any(|(index, name, scheduled)| {
                    std::ptr::eq(*scheduled, *argument)
                        && self.bc_call_argument_effect(call, *index, *name) == CallArgumentEffect::ExclusiveBorrow
                })
            })
            .collect()
    }

    /// A `&T!` variable or field read as a value (`p`, `t.r`).
    /// `const q = p` / `const q = self.r` with `p`, `self.r` of type `&T!`:
    /// the binding reborrows the capability instead of moving it (as a
    /// holder storing it does), so the source is usable again once `q` is
    /// no longer used.
    /// A binding that reborrows an exclusive capability instead of moving
    /// it: `const q: &T! = p` (exclusive) or `const r: &T = p` / `= c.buf`
    /// (shared, audit 2026-12-08: it moved the field).
    fn bc_is_reborrow_binding(&self, binding_ty: Option<&TypeKind>, value: &Expr) -> bool {
        binding_ty.is_some_and(|ty| {
            matches!(self.resolve_type_aliases(ty), TypeKind::MutRef { .. } | TypeKind::Ref { .. })
        }) && self.bc_is_exclusive_capability(value)
    }

    /// While a reborrowing binding lives, the capability it came from (and
    /// the root that holds it) is exclusively borrowed; a shared reborrow
    /// only shares it (reads stay valid, writes through it conflict).
    fn bc_freeze_reborrowed_capability(&self, name: &str, value: &Expr, env: &mut MoveEnv) {
        let Some(depth) = env.binding_depth(name) else {
            return;
        };
        let exclusive = env
            .lookup(name)
            .and_then(|var| var.ty.as_ref())
            .is_some_and(|ty| matches!(self.resolve_type_aliases(ty), TypeKind::MutRef { .. }));
        for root in self.bc_exclusive_roots(&[value], env) {
            if exclusive {
                env.reborrow_freezes.insert(root.binding);
            }
            env.extend_holder_loan(&root, exclusive, value.span, depth);
        }
    }

    fn bc_is_exclusive_capability(&self, expr: &Expr) -> bool {
        matches!(strip_groups(expr).node, ExprKind::Ident(_) | ExprKind::Field { .. } | ExprKind::Index { .. })
            && self
                .bc_annotated_type(expr)
                .is_some_and(|ty| matches!(self.resolve_type_aliases(&ty), TypeKind::MutRef { inner } if !matches!(inner.node, TypeKind::Str)))
    }

    /// Roots whose exclusive capability a value carries (D-037 stage 2b):
    /// `&place!`, and `&T!` variables or fields moved into it (`W { r: p }`,
    /// `W { r: t.r }`). A holder keeping such a value keeps these roots
    /// exclusively borrowed, not merely shared.
    /// A non-reference value that may carry an exclusive capability (a
    /// holder of `&T!`, a closure, an `Option[fn]`).
    fn bc_may_carry_held_capability(&self, ty: &TypeKind) -> bool {
        !matches!(self.resolve_type_aliases(ty), TypeKind::Ref { .. } | TypeKind::MutRef { .. })
            && self.bc_reaches_exclusive_reference(ty)
    }

    /// The exclusively borrowed roots the local `name` holds.
    fn bc_held_exclusive_roots(&self, name: &str, env: &MoveEnv) -> Vec<OwnerRoot> {
        env.lookup(name)
            .map(|var| {
                var.view_origins
                    .iter()
                    .filter_map(|origin| origin.storage_root())
                    .filter(|root| env.root(root).is_some_and(|owner| owner.exclusive_borrow.is_some()))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    fn bc_exclusive_roots(&self, sources: &[&Expr], env: &MoveEnv) -> BTreeSet<OwnerRoot> {
        let mut roots = BTreeSet::new();
        let mut pending: Vec<&Expr> = sources.to_vec();
        while let Some(expr) = pending.pop() {
            match &expr.node {
                ExprKind::Unary { op: UnaryOpKind::RefMut, expr: place } => {
                    if let ExprKind::Ident(name) = &projection_base(place).node
                        && let Some(owner) = env.owner_root(name)
                    {
                        roots.insert(OwnerRoot { field: self.bc_root_field(place, env), ..owner });
                    }
                }
                // A capability read out of a temporary (`M { r: &w! }.r`,
                // `[&w!][0]`, `hold(&w!).r`) is the one its operand carries
                // (plan C20jl).
                ExprKind::Field { .. } | ExprKind::Index { .. }
                    if !matches!(projection_base(expr).node, ExprKind::Ident(_))
                        && self.bc_annotated_type(expr).is_some_and(|ty| {
                            matches!(self.resolve_type_aliases(&ty), TypeKind::MutRef { .. })
                                || self.bc_may_carry_held_capability(&ty)
                        }) =>
                {
                    for (operand, _) in self.bc_part_operands(expr) {
                        match &strip_groups(operand).node {
                            ExprKind::Field { object, .. } | ExprKind::Index { object, .. }
                                if self.bc_projects_through_reference(object) =>
                            {
                                pending.push(object);
                            }
                            _ => pending.push(operand),
                        }
                    }
                }
                ExprKind::Ident(_) | ExprKind::Field { .. } | ExprKind::Index { .. }
                    if self
                        .bc_annotated_type(expr)
                        .is_some_and(|ty| matches!(self.resolve_type_aliases(&ty), TypeKind::MutRef { .. })) =>
                {
                    if let ExprKind::Ident(name) = &projection_base(expr).node
                        && let Some(owner) = env.owner_root(name)
                    {
                        roots.insert(owner);
                    }
                }
                // A value that may carry a capability read out of a holder
                // (`f = g` of a closure, `h.f`, `a[0]`, `o` of `Option[fn]`)
                // carries the exclusive loans the holder holds (plan C20de).
                ExprKind::Ident(_) | ExprKind::Field { .. } | ExprKind::Index { .. }
                    if self.bc_annotated_type(expr).is_some_and(|ty| self.bc_may_carry_held_capability(&ty)) =>
                {
                    if let ExprKind::Ident(name) = &projection_base(expr).node {
                        roots.extend(self.bc_held_exclusive_roots(name, env));
                    }
                }
                ExprKind::Group(inner)
                | ExprKind::Cast { expr: inner, .. }
                | ExprKind::Try { expr: inner }
                | ExprKind::Assign { value: inner, .. } => pending.push(inner),
                ExprKind::StructInit { fields, .. } => pending.extend(fields.iter().map(|(_, value)| value)),
                ExprKind::ArrayLit(elements) => pending.extend(elements.iter()),
                // A closure capturing `p: &T!` holds its capability like
                // `W { r: p }` does (D-038 item 8): `p` stays exclusively
                // reborrowed while the closure lives.
                ExprKind::Closure { params, body, .. } => {
                    let mut names = Vec::new();
                    super::typecheck::collect_expr_identifiers(body, &mut names);
                    for name in names {
                        if params.contains(&name) {
                            continue;
                        }
                        // A captured holder (`w` with `w.r: &T!`, `[&t!]`, a
                        // closure `g`) carries what it holds (plan C20de).
                        if env
                            .lookup(&name)
                            .and_then(|var| var.ty.as_ref())
                            .is_some_and(|ty| self.bc_may_carry_held_capability(ty))
                        {
                            roots.extend(self.bc_held_exclusive_roots(&name, env));
                        }
                        if env.lookup(&name).and_then(|var| var.ty.as_ref()).is_some_and(|ty| {
                            matches!(self.resolve_type_aliases(ty), TypeKind::MutRef { .. })
                        }) && let Some(owner) = env.owner_root(&name)
                        {
                            roots.insert(owner);
                            // And what `p` reborrows: a closure stored in an
                            // outer `fn` variable outlives `p`'s block (plan
                            // C20de: `f = || m.push_str(..)` with `m = &t!`
                            // left `t` free after the block).
                            if let Some(var) = env.lookup(&name) {
                                roots.extend(var.view_origins.iter().filter_map(|origin| origin.storage_root().cloned()));
                            }
                        }
                    }
                }
                // `if`/`match` results: any arm may supply the value, and an
                // arm binding may carry the scrutinee's capability out
                // (`match Some(H { r: &o! }) { Some(x) => x, ... }`).
                ExprKind::Match { scrutinee, arms } => {
                    // A place scrutinee keeps its own loans; a temporary one
                    // is consumed and its capability flows into the arms.
                    if !is_place_expr(scrutinee) {
                        pending.push(scrutinee);
                    }
                    pending.extend(arms.iter().map(|arm| &arm.expr));
                }
                ExprKind::Call { args, named_args, .. } | ExprKind::MethodCall { args, named_args, .. } => {
                    // The result carries only what it may retain (`keep(&o!,
                    // s)` returning `s` leaves `o` free); without facts, any
                    // argument.
                    let retained = self.bc_result_retained_arguments(expr);
                    pending.extend(
                        args.iter()
                            .chain(named_args.iter().map(|(_, value)| value))
                            .filter(|argument| {
                                // A text copied out of `&s!` of a `str` never
                                // points into `s` (plan C20km).
                                !self.bc_str_result_through_str_reference(expr, argument)
                                    && retained
                                        .as_ref()
                                        .is_none_or(|kept| kept.iter().any(|kept| std::ptr::eq(*kept, *argument)))
                            }),
                    );
                    if let ExprKind::MethodCall { object, .. } = &expr.node
                        && (!is_place_expr(object)
                            || self.bc_has_consuming_receiver(expr)
                            || (self.bc_annotated_type(expr).is_some_and(|ty| {
                                matches!(self.resolve_type_aliases(&ty), TypeKind::MutRef { .. })
                            }) && !self.bc_has_explicit_shared_receiver(expr)
                                && retained.as_ref().is_none_or(|kept| {
                                    kept.iter().any(|kept| std::ptr::eq(*kept, object.as_ref()))
                                })))
                    {
                        // A consumed receiver may hand its capability to the
                        // result (`Some(H { r: &s! }).unwrap()`).
                        pending.push(object);
                        // A holder local carrying an exclusive capability
                        // (`o` of `Option[&Array[str]!]`) hands it over too
                        // (`o.unwrap().push(view)`, plan C20bp): a store
                        // through the result is recorded at the holder, which
                        // reaches the capability's owner.
                        if let ExprKind::Ident(name) = &strip_groups(object).node
                            && env.lookup(name).and_then(|var| var.ty.as_ref()).is_some_and(|ty| {
                                !matches!(self.resolve_type_aliases(ty), TypeKind::Ref { .. } | TypeKind::MutRef { .. })
                                    && self.bc_may_hold_exclusive_reference(ty, &mut HashSet::new())
                            })
                            && let Some(owner) = env.owner_root(name)
                        {
                            roots.insert(owner);
                        }
                    }
                    // A callee keeping a parameter's exclusive capability
                    // (`fn dup(self: &W!) W { ret W { r: self.r }; }`) moves
                    // it out of the argument (`w.dup()` freezes `w`).
                    // Only the field or element it was given (`idm(&p.x!)`
                    // leaves `p.y` free, plan C20kl).
                    for argument in self.bc_capturing_arguments(expr) {
                        if let ExprKind::Ident(name) = &projection_base(argument).node
                            && let Some(owner) = env.owner_root(name)
                        {
                            roots.insert(OwnerRoot { field: self.bc_root_field(argument, env), ..owner });
                        }
                    }
                }
                _ => {}
            }
        }
        roots
    }

    /// The closed set of named functions an indirect call can reach, and the
    /// argument expressions of each parameter slot (D-037 item 4): a call
    /// through a `fn` value (slots are the arguments) or a `dyn Trait` method
    /// (slot 0 is the receiver). `None` when the set is open or contains a
    /// closure literal (closure bodies have no per-closure borrow summaries).
    fn bc_indirect_targets<'e>(&self, call: &'e Expr) -> Option<(Vec<String>, Vec<Vec<&'e Expr>>)> {
        match &call.node {
            ExprKind::Call { callee, args, named_args, .. } if named_args.is_empty() => {
                let ty = self.bc_annotated_type(callee)?;
                if !matches!(self.resolve_type_aliases(&ty), TypeKind::Fn { .. }) {
                    return None;
                }
                let targets = self.closed_function_value_targets(&ty)?;
                if !targets.closures.is_empty() || targets.callees.is_empty() {
                    return None;
                }
                Some((targets.callees, args.iter().map(|argument| vec![argument]).collect()))
            }
            ExprKind::MethodCall { object, method, args, named_args, .. } if named_args.is_empty() => {
                let trait_name = match self.resolve_type_aliases(&self.bc_annotated_type(object)?) {
                    TypeKind::Dyn { trait_name } => trait_name,
                    TypeKind::Ref { inner } | TypeKind::MutRef { inner } => match self.resolve_type_aliases(&inner.node) {
                        TypeKind::Dyn { trait_name } => trait_name,
                        _ => return None,
                    },
                    _ => return None,
                };
                let callees = self.closed_dynamic_targets(&trait_name, method)?;
                if callees.is_empty() {
                    return None;
                }
                let slots = std::iter::once(vec![object.as_ref()])
                    .chain(args.iter().map(|argument| vec![argument]))
                    .collect();
                Some((callees, slots))
            }
            _ => None,
        }
    }

    /// The parameter slots whose views or references an indirect call's
    /// result may retain: the union over its closed targets, or `None` when
    /// a target has no retention summary.
    fn bc_indirect_result_retention(&self, callees: &[String]) -> Option<BTreeSet<usize>> {
        let mut retained = BTreeSet::new();
        for callee in callees {
            retained.extend(self.result_retention.get(callee)?.iter().copied());
        }
        Some(retained)
    }

    /// The borrow summaries of a bodiless (QZI) callee, from its verified
    /// and complete ownership record. `None` for source callees, unverified
    /// or incomplete records, variadic or generic callees and slot-layout
    /// mismatches; those keep the conservative rules.
    fn certified_borrows(&self, callee: &str) -> Option<CertifiedBorrows> {
        use crate::bytecode::effects::slot_bit;
        if self.source_function_symbols.contains(callee) {
            return None;
        }
        let record = self.certified_effects.get(callee)?;
        if !self.generic_params_for_function(callee).is_empty()
            || *record == crate::bytecode::QziOwnershipRecord::unverified(usize::from(record.param_count))
        {
            return None;
        }
        let layout = self.fn_value_layouts.get(callee)?;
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
        let parameters = |set: u64| -> BTreeSet<usize> {
            slots
                .iter()
                .enumerate()
                .filter(|(slot, _)| set & slot_bit(*slot) != 0)
                .filter_map(|(_, parameter)| *parameter)
                .collect()
        };
        let symbol = self.resolve_symbol(callee)?;
        // A value loaded through a parameter carries a borrow unless the
        // parameter only reaches primitive scalars (`&i32`, `i32`): then it
        // is a plain number. Direct uses (the parameter's value or an
        // address computed from it) always count.
        let scalar_only = |slot: &usize| {
            symbol.params.get(*slot).is_some_and(|ty| match self.resolve_type_aliases(ty) {
                TypeKind::Ref { inner } | TypeKind::MutRef { inner } => is_primitive_scalar(&self.resolve_type_aliases(&inner.node)),
                other => is_primitive_scalar(&other),
            })
        };
        let borrowing = |all: u64, direct: u64| -> BTreeSet<usize> {
            let direct = parameters(direct);
            parameters(all)
                .into_iter()
                .filter(|slot| direct.contains(slot) || !scalar_only(slot))
                .collect()
        };
        // Slots reaching code the record cannot see (an incomplete record)
        // may be retained or stored anywhere: count them in every set.
        let unknown = record.unknown;
        let stored = borrowing(record.stored | unknown, record.stored_direct | unknown);
        let retained: BTreeSet<usize> = borrowing(record.returned | unknown, record.returned_direct | unknown)
            .union(&stored)
            .copied()
            .collect();
        // Only an exclusive reference parameter is a place the caller still
        // sees after the call; a value parameter was moved or copied in.
        let stores: BTreeSet<(usize, usize)> = parameters(record.writes_through | unknown)
            .into_iter()
            .filter(|target| {
                symbol
                    .params
                    .get(*target)
                    .is_some_and(|ty| self.bc_may_hold_exclusive_reference(ty, &mut HashSet::new()))
            })
            // A holder may store what it holds through a reference that it
            // holds (`bc_apply_holder_store` looks at its type).
            .flat_map(|target| stored.iter().map(move |source| (target, *source)))
            .collect();
        let captured = retained
            .iter()
            .copied()
            .filter(|slot| symbol.params.get(*slot).is_some_and(|ty| self.bc_may_hold_exclusive_reference(ty, &mut HashSet::new())))
            .collect();
        Some(CertifiedBorrows { retained, stores, captured })
    }

    /// Whether a value of `ty` may hold an exclusive reference (`&T!`),
    /// through fields, payloads and type arguments.
    pub(super) fn bc_may_hold_exclusive_reference(&self, ty: &TypeKind, visiting: &mut HashSet<String>) -> bool {
        match self.resolve_type_aliases(ty) {
            TypeKind::MutRef { .. } | TypeKind::Dyn { .. } => true,
            TypeKind::Ref { inner } => self.bc_may_hold_exclusive_reference(&inner.node, visiting),
            TypeKind::Array { elem_ty, .. } | TypeKind::Slice { elem_ty } => {
                self.bc_may_hold_exclusive_reference(&elem_ty.node, visiting)
            }
            TypeKind::Named { name, type_args } => {
                if type_args.iter().any(|argument| self.bc_may_hold_exclusive_reference(&argument.node, visiting)) {
                    return true;
                }
                if !visiting.insert(name.clone()) {
                    return false;
                }
                let fields: Vec<TypeKind> = self
                    .struct_defs
                    .get(&name)
                    .map(|fields| fields.iter().map(|(_, ty)| ty.clone()).collect())
                    .or_else(|| {
                        self.enums.get(&name).map(|info| info.variant_fields.values().flatten().cloned().collect())
                    })
                    .unwrap_or_default();
                fields.iter().any(|field| self.bc_may_hold_exclusive_reference(field, visiting))
            }
            _ => false,
        }
    }

    /// Arguments of `call` in the slots whose exclusive capability the callee
    /// keeps (`param_exclusive_captures`), with `&place!` unwrapped.
    fn bc_capturing_arguments<'e>(&self, call: &'e Expr) -> Vec<&'e Expr> {
        let (captured, slots) = if let Some((callees, slots)) = self.bc_indirect_targets(call) {
            let captured: BTreeSet<usize> = callees
                .iter()
                .filter_map(|callee| self.param_exclusive_captures.get(callee))
                .flatten()
                .copied()
                .collect();
            (captured, slots)
        } else {
            let Some(callee) = self.bc_resolved_call_name(call) else {
                return Vec::new();
            };
            let Some(captured) = self
                .param_exclusive_captures
                .get(callee)
                .cloned()
                .or_else(|| self.certified_borrows(callee).map(|borrows| borrows.captured))
            else {
                return Vec::new();
            };
            let Some(slots) = self.ownership_call_argument_slots(call, callee) else {
                return Vec::new();
            };
            // A callee keeps an exclusive capability only in its result or
            // by storing it into another argument. For a concrete
            // specialization with its own result retention (plan C20cg),
            // a slot its result does not retain and no store takes is free
            // after the call (plan C20do: a generic wrapper forwarding `&P!`
            // captured `p` through the template's result retention).
            // Stores are still covered at the call site: a call of a generic
            // function never applies a store summary, so every `&x!`
            // argument is assumed to receive the others (review of C20do).
            // If generic templates ever get exact store summaries, this
            // filter must take them from the specialization.
            let captured = match self
                .retention_call_specialization(call)
                .and_then(|id| self.specialized_result_retention.get(&id))
            {
                Some(retained) => {
                    let stored: BTreeSet<usize> = self
                        .param_view_stores
                        .get(callee)
                        .into_iter()
                        .flatten()
                        .filter(|(target, source)| target != source)
                        .map(|(_, source)| *source)
                        .collect();
                    captured
                        .into_iter()
                        .filter(|slot| retained.contains(slot) || stored.contains(slot))
                        .collect()
                }
                None => captured,
            };
            (captured, slots)
        };
        captured
            .iter()
            .filter_map(|slot| slots.get(*slot))
            .flatten()
            .map(|argument| match &argument.node {
                ExprKind::Unary { op: UnaryOpKind::RefMut | UnaryOpKind::Ref, expr: place } => place.as_ref(),
                _ => *argument,
            })
            .collect()
    }

    /// Record the parameter slots among `roots` as captured by the current
    /// function (`param_exclusive_captures`). A root may also hold what was
    /// stored into it (`self.c = c; ret self;`): a parameter whose type
    /// reaches no exclusive reference (`c: &C`) gives no capability away
    /// (plan C20kz).
    fn bc_note_exclusive_captures(&mut self, roots: &BTreeSet<OwnerRoot>, env: &MoveEnv) {
        let Some(callable) = self.current_function.last().cloned() else {
            return;
        };
        let shared_only: HashSet<usize> = self
            .resolve_symbol(&callable)
            .map(|symbol| {
                (symbol.params.iter().enumerate())
                    .filter(|(_, ty)| {
                        // `h: &H` reaches the `&T!` that an `H` holds.
                        let mut referent = self.resolve_type_aliases(ty);
                        while let TypeKind::Ref { inner } = &referent {
                            referent = self.resolve_type_aliases(&inner.node);
                        }
                        !self.bc_reaches_exclusive_reference(&referent)
                    })
                    .map(|(slot, _)| slot)
                    .collect()
            })
            .unwrap_or_default();
        for root in roots {
            let Some(variable) = env.root(root) else {
                continue;
            };
            for origin in &variable.view_origins {
                if let ViewOrigin::Parameter { slot, closure: false, .. } = origin
                    && !shared_only.contains(slot)
                {
                    self.param_exclusive_captures.entry(callable.clone()).or_default().insert(*slot);
                }
            }
        }
    }

    /// `expr` reads a reference out of a field or element of a temporary.
    fn bc_reads_reference_from_temporary(&self, expr: &Expr) -> bool {
        let expr = strip_groups(expr);
        // The value a user `Index` returned is a temporary (`g[0].r`); a
        // reference it returned is handled as a call result.
        let mut object = expr;
        let mut index_value = false;
        while let ExprKind::Field { object: inner, .. } | ExprKind::Index { object: inner, .. } = &object.node {
            object = strip_groups(inner);
            index_value |= self.bc_is_index_value(object);
        }
        matches!(expr.node, ExprKind::Field { .. } | ExprKind::Index { .. })
            && !self.bc_is_user_index(expr)
            && (index_value || !matches!(projection_base(expr).node, ExprKind::Ident(_)))
            && self.bc_annotated_type(expr).is_some_and(|ty| {
                matches!(self.resolve_type_aliases(&ty), TypeKind::Ref { .. } | TypeKind::MutRef { .. })
            })
    }

    /// Whether `object` of a projection leads to a value stored elsewhere: a
    /// reference or a slice.
    fn bc_projects_through_reference(&self, object: &Expr) -> bool {
        self.bc_annotated_type(object).is_some_and(|ty| {
            matches!(
                self.resolve_type_aliases(&ty),
                TypeKind::Ref { .. } | TypeKind::MutRef { .. } | TypeKind::Slice { .. }
            )
        })
    }

    /// `p` of `p.r` and `p.a.r`, where `p` is a reference and `r: &T`: the
    /// reference through which the holder of `r` is reached.
    fn bc_reference_to_holder<'e>(&self, place: &'e Expr) -> Option<&'e Expr> {
        let is_reference = |expr: &Expr, exclusive: bool| {
            self.bc_annotated_type(expr).is_some_and(|ty| match self.resolve_type_aliases(&ty) {
                TypeKind::Ref { .. } => true,
                TypeKind::MutRef { .. } => exclusive,
                _ => false,
            })
        };
        let mut place = strip_groups(place);
        if !is_reference(place, false) {
            return None;
        }
        while let ExprKind::Field { object, .. } = &place.node {
            place = strip_groups(object);
            if is_reference(place, true) {
                return Some(place);
            }
        }
        None
    }

    /// The operands that supply the field or element `part` of a temporary:
    /// `&x` for `H { r: &x, q: &y }.r`, every element for `[&x, &y][i]`.
    /// The flag is false for an operand of which `part` is only a piece
    /// (`hold(&w)` for `hold(&w).r`).
    fn bc_part_operands<'e>(&self, part: &'e Expr) -> Vec<(&'e Expr, bool)> {
        let part = strip_groups(part);
        let (ExprKind::Field { object, .. } | ExprKind::Index { object, .. }) = &part.node else {
            return vec![(part, true)];
        };
        if self.bc_projects_through_reference(object) || self.bc_is_user_index(part) {
            return vec![(part, true)];
        }
        let mut operands = Vec::new();
        for (operand, whole) in self.bc_part_operands(object) {
            match (&strip_groups(operand).node, &part.node) {
                (ExprKind::StructInit { fields, .. }, ExprKind::Field { name, .. })
                    if whole && fields.iter().any(|(field, _)| field == name) =>
                {
                    operands.extend(fields.iter().filter(|(field, _)| field == name).map(|(_, value)| (value, true)));
                }
                (ExprKind::ArrayLit(elements), ExprKind::Index { indices, .. }) if whole => {
                    let element = match indices.as_slice() {
                        [index] => match strip_groups(index).node {
                            ExprKind::Literal(Literal::Int(k)) => usize::try_from(k).ok().and_then(|k| elements.get(k)),
                            _ => None,
                        },
                        _ => None,
                    };
                    match element {
                        Some(element) => operands.push((element, true)),
                        None => operands.extend(elements.iter().map(|element| (element, true))),
                    }
                }
                _ => operands.push((operand, false)),
            }
        }
        operands
    }

    /// What a reference read out of a temporary borrows: what the operand
    /// supplying it borrows, and behind a reference (`d.get_ref(0).r`,
    /// `h.view(0, 1)[0]`) what the values stored there hold, never their
    /// container (plan C20jl).
    fn bc_temporary_part_origins(&self, part: &Expr, env: &MoveEnv) -> BTreeSet<ViewOrigin> {
        let mut origins = BTreeSet::new();
        for (operand, whole) in self.bc_part_operands(part) {
            let place = strip_groups(operand);
            if let ExprKind::Field { object, .. } | ExprKind::Index { object, .. } = &place.node
                && self.bc_projects_through_reference(object)
            {
                origins.extend(self.bc_deref_copy_origins(object, env));
            } else if whole {
                origins.extend(self.bc_referent_view_origins(operand, env));
            } else if let ExprKind::Unary { op: UnaryOpKind::Deref, expr: reference } = &place.node {
                origins.extend(self.bc_deref_copy_origins(reference, env));
            } else {
                origins.extend(self.bc_view_origins(operand, env));
                origins.extend(self.bc_borrowed_argument_origins(operand, env));
            }
        }
        origins
    }

    /// Views a callee can derive from an argument: those of the value, and
    /// for `&place` / `&place!` the owner `place` itself.
    fn bc_referent_view_origins(&self, argument: &Expr, env: &MoveEnv) -> BTreeSet<ViewOrigin> {
        if let Some(value) = self.bc_reference_read_from_literal(argument) {
            return self.bc_referent_view_origins(value, env);
        }
        let mut origins = self.bc_view_origins(argument, env);
        // Parentheses and casts pass the reference on (`a.push((&w.n))`,
        // plan C20jl).
        let argument = match &argument.node {
            ExprKind::Group(_) | ExprKind::Cast { .. } => {
                let inner = strip_casts(argument);
                if std::ptr::eq(inner, argument) {
                    inner
                } else {
                    origins.extend(self.bc_referent_view_origins(inner, env));
                    return origins;
                }
            }
            // `(p = &w)` yields the assigned reference (plan C20jv).
            ExprKind::Assign { value, .. } => {
                origins.extend(self.bc_referent_view_origins(value, env));
                return origins;
            }
            // `o?` yields what the `Option` or `Result` holds (batch 19
            // review: `a.push(o?)` stored a reference with no loan).
            ExprKind::Try { expr: inner } => {
                origins.extend(self.bc_view_origins(inner, env));
                origins.extend(self.bc_borrowed_argument_origins(inner, env));
                return origins;
            }
            _ => argument,
        };
        // A reference chosen by an `if` or `match` (`if c { &a } else { &b }`)
        // refers to what any arm refers to (review 2026-12-08: the arms'
        // places were dropped, so `id(if c { &y } else { &x })` left `y`
        // unborrowed and a closure could return `&n` of its parameter).
        if let ExprKind::Match { scrutinee, arms } = &strip_groups(argument).node {
            for arm in arms {
                let arm_env = self.bc_match_arm_env(scrutinee, arms, arm, env);
                origins.extend(self.bc_referent_view_origins(&arm.expr, &arm_env));
            }
            return origins;
        }
        // A reference returned by a call (`items.push(b.get_ref(0))`,
        // `items.push(pick(&x))`) borrows what that call's result retains.
        if matches!(strip_groups(argument).node, ExprKind::Call { .. } | ExprKind::MethodCall { .. })
            && self.bc_annotated_type(argument).is_some_and(|ty| {
                matches!(self.resolve_type_aliases(&ty), TypeKind::Ref { .. } | TypeKind::MutRef { .. })
            })
        {
            origins.extend(self.bc_borrowed_argument_origins(argument, env));
        }
        // `*v` with `v: &&String` copies the inner reference out.
        if let ExprKind::Unary { op: UnaryOpKind::Deref, expr: reference } = &strip_groups(argument).node
            && self.bc_annotated_type(argument).is_some_and(|ty| {
                matches!(self.resolve_type_aliases(&ty), TypeKind::Ref { .. } | TypeKind::MutRef { .. })
            })
        {
            origins.extend(self.bc_deref_copy_origins(reference, env));
        }
        // A reference parameter passed on (`keep(h, o)` with `o: &String`).
        if let ExprKind::Ident(name) = &argument.node
            && self.bc_annotated_type(argument).is_some_and(|ty| {
                matches!(self.resolve_type_aliases(&ty), TypeKind::Ref { .. } | TypeKind::MutRef { .. })
            })
            && let Some(variable) = env.lookup(name)
        {
            origins.extend(variable.view_origins.iter().cloned());
        }
        // A reference read back out of a holder (`t.r`, `self.r`, `items[0].r`)
        // borrows whatever the holder borrows (D-037). A shared one read
        // through a reference to the holder (`p.r` with `p = &h`) does as
        // well, not the holder itself (plan C20kp).
        if let Some(reference) = self.bc_reference_to_holder(argument) {
            origins.extend(self.bc_deref_copy_origins(reference, env));
        } else if matches!(strip_groups(argument).node, ExprKind::Field { .. } | ExprKind::Index { .. })
            && self.bc_annotated_type(argument).is_some_and(|ty| {
                matches!(self.resolve_type_aliases(&ty), TypeKind::Ref { .. } | TypeKind::MutRef { .. })
            })
            && let ExprKind::Ident(name) = &projection_base(argument).node
            && let Some(variable) = env.lookup(name)
        {
            // With an exact attribution, what that field holds (plan C20cd:
            // `const o = q.r` took what only `q.w` views).
            // A `&T!` read back keeps the holder's whole capability.
            let capability = self
                .bc_annotated_type(argument)
                .is_none_or(|ty| self.bc_reaches_exclusive_reference(&ty));
            match (variable.exact_field_origins().filter(|_| !capability), self.bc_field_path(argument)) {
                (Some(map), Some((_, path))) => origins.extend(field_origins_at(&map, &path)),
                _ => origins.extend(variable.view_origins.iter().cloned()),
            }
        }
        // A reference returned by a user `Index` (`g[0]`) may point into `g`,
        // like the result of a method (plan C20jw).
        // Its result retention says whether it may, or whether it returns an
        // operand (`g[&w]`, batch 19 review).
        if self.bc_is_user_index_reference(argument)
            && let ExprKind::Index { object, indices } = &strip_groups(argument).node
        {
            if self.bc_user_index_retains(object, 0) {
                origins.extend(self.bc_owner_origins(object, env));
                if self.bc_user_index_may_address(object) {
                    origins.extend(self.bc_lent_storage_origin(object, env));
                }
            }
            if self.bc_user_index_retains(object, 1) {
                for index in indices {
                    origins.extend(self.bc_passed_reference_origins(index, env));
                }
            }
        }
        // A reference read out of a temporary (`B { r: &w.n }.r`, `[&n][0]`,
        // `hold(&w).r`) borrows what the temporary holds there (plan C20jl).
        if self.bc_reads_reference_from_temporary(argument) {
            origins.extend(self.bc_temporary_part_origins(argument, env));
        }
        if let ExprKind::Unary { op: UnaryOpKind::Ref | UnaryOpKind::RefMut, expr: place } = &argument.node {
            origins.extend(self.bc_view_origins(place, env));
            if let ExprKind::Ident(name) = &projection_base(place).node {
                // Through a reference variable (`&p.a` with `p: &P`) the place
                // lives in `p`'s referent, not in `p` itself. `&r` of the
                // reference variable itself points at `r`'s own slot: it
                // borrows `r` too (plan C20 U1: `o = Some(&r)` outlived an
                // inner-scope `r` and read a dead slot).
                let reference_base = self
                    .bc_annotated_type(projection_base(place))
                    .is_some_and(|ty| matches!(self.resolve_type_aliases(&ty), TypeKind::Ref { .. } | TypeKind::MutRef { .. }));
                let projected = !matches!(strip_groups(place).node, ExprKind::Ident(_));
                let referent = env.lookup(name).map(|variable| variable.view_origins.clone()).unwrap_or_default();
                if reference_base && !projected {
                    origins.extend(referent);
                    if let Some(owner) = env.owner_root(name) {
                        origins.insert(ViewOrigin::Owner(owner));
                    }
                } else if reference_base && !referent.is_empty() {
                    origins.extend(referent);
                } else if let Some(owner) = env.owner_root(name) {
                    // `&p.a` reaches only `p.a` (field-level origins).
                    origins.insert(ViewOrigin::Owner(OwnerRoot { field: self.bc_root_field(place, env), ..owner }));
                }
            }
        }
        origins
    }

    /// Whether destroying a `ty` value runs a user `free` hook (on the value,
    /// a field, a payload or an element). Such a hook can read views the value
    /// holds after their owner changed, so it cannot hold a local's view
    /// (D-037). Library hooks (`String`, `Array`, ...) only release storage.
    fn bc_has_user_drop_hook(&self, ty: &TypeKind, visiting: &mut HashSet<String>) -> bool {
        let TypeKind::Named { name, type_args } = self.resolve_type_aliases(ty) else {
            return match self.resolve_type_aliases(ty) {
                TypeKind::Array { elem_ty, .. } | TypeKind::Slice { elem_ty } => {
                    self.bc_has_user_drop_hook(&elem_ty.node, visiting)
                }
                _ => false,
            };
        };
        if !visiting.insert(name.clone()) {
            return false;
        }
        let release = format!("{name}.free");
        if self.consuming_receiver_methods.contains(&release)
            && self
                .resolve_symbol(&release)
                // A dependency package's hook is user code (audit
                // 2026-12-08: it read a freed view across packages).
                .is_some_and(|symbol| !self.is_standard_library_span(symbol.span))
        {
            return true;
        }
        let fields: Vec<TypeKind> = self
            .struct_defs
            .get(&name)
            .map(|fields| fields.iter().map(|(_, ty)| ty.clone()).collect())
            .or_else(|| {
                self.enums
                    .get(&name)
                    .map(|info| info.variant_fields.values().flatten().cloned().collect())
            })
            .unwrap_or_default();
        fields
            .iter()
            .chain(type_args.iter().map(|argument| &argument.node))
            .any(|field| self.bc_has_user_drop_hook(field, visiting))
    }

    /// Reject a local owner's view held by a value with a user drop hook.
    fn bc_reject_views_in_drop_hook_value(
        &mut self,
        ty: Option<&TypeKind>,
        origins: &BTreeSet<ViewOrigin>,
        span: Span,
    ) {
        let Some(ty) = ty else { return };
        if !self.bc_has_user_drop_hook(ty, &mut HashSet::new()) {
            return;
        }
        if let Some(owner) = origins.iter().find_map(|origin| match origin {
            ViewOrigin::Owner(root) => Some(root.name.clone()),
            ViewOrigin::Temporary => Some("a temporary".to_string()),
            _ => None,
        }) {
            self.push_error(
                span,
                "S10",
                format!(
                    "a value of `{ty}` runs a `free` hook when destroyed, so it cannot hold a view of `{owner}`; store an owned copy (`.to_string()`)"
                ),
            );
        }
    }

    /// The local variable owning the place `target` (`n.first`, `items[0]`),
    /// when it is an aggregate value rather than a reference or parameter.
    /// The local reference variable `r` a write `*pp` lands in, when `pp`
    /// (`&(&T)!`, a local) can only point at `r`: every other root `pp`
    /// names is an owner holding no views (`x` that `r` refers to). Outside
    /// loops only.
    fn bc_local_reference_slot(&self, target: &Expr, env: &MoveEnv) -> Option<OwnerRoot> {
        // In a loop `pp`'s origins describe only the first pass: a later
        // `pp = &r2!` in the body makes the next `*pp` write `r2` (review of
        // plan C20ap: use after free).
        if env.loop_depth > 0 {
            return None;
        }
        let ExprKind::Unary { op: UnaryOpKind::Deref, expr: inner } = &strip_groups(target).node else {
            return None;
        };
        let ExprKind::Ident(name) = &strip_groups(inner).node else {
            return None;
        };
        let pointer = env.lookup(name)?;
        let TypeKind::MutRef { inner: pointee } = self.resolve_type_aliases(pointer.ty.as_ref()?) else {
            return None;
        };
        if !matches!(self.resolve_type_aliases(&pointee.node), TypeKind::Ref { .. } | TypeKind::Str) {
            return None;
        }
        let mut slot: Option<OwnerRoot> = None;
        for origin in &pointer.view_origins {
            let ViewOrigin::Owner(root) = origin else {
                return None;
            };
            let ty = env.root(root)?.ty.as_ref()?;
            match self.resolve_type_aliases(ty) {
                TypeKind::Ref { .. } | TypeKind::Str if root.field.is_none() => {
                    if slot.as_ref().is_some_and(|slot| slot.binding != root.binding) {
                        return None;
                    }
                    slot = Some(root.clone());
                }
                other if !self.bc_may_hold_borrowed_views(&other) => {}
                _ => return None,
            }
        }
        slot
    }

    /// Whether `expr`'s value designates storage elsewhere: a reference, a
    /// slice, a raw pointer, or a type parameter (it may be a reference). A
    /// place projected from it lies in that storage. `unknown`: the answer
    /// for an expression without a recorded type.
    fn bc_reaches_storage_indirectly(&self, expr: &Expr, unknown: bool) -> bool {
        self.bc_annotated_type(expr).map_or(unknown, |ty| match self.resolve_type_aliases(&ty) {
            TypeKind::Ref { .. } | TypeKind::MutRef { .. } | TypeKind::RawPtr { .. } | TypeKind::Slice { .. } => true,
            TypeKind::Named { name, type_args } => {
                type_args.is_empty() && self.current_generic_params.iter().flatten().any(|parameter| *parameter == name)
            }
            _ => false,
        })
    }

    /// The local whose own storage holds place `target` (a field or element
    /// of it, reached through no reference): what is stored there is
    /// checked where the local escapes. A local that already holds a view
    /// of a parameter (`var h = Hh { s: t }; h.s = x`) is still such a
    /// local (batch 5 review round 2).
    fn bc_local_container_root(&self, target: &Expr, env: &MoveEnv) -> Option<String> {
        let mut root = target;
        let mut indirect = false;
        loop {
            if !std::ptr::eq(root, target) && !matches!(root.node, ExprKind::Ident(_)) {
                indirect |= self.bc_reaches_storage_indirectly(root, false);
            }
            match &root.node {
                ExprKind::Field { object, .. } | ExprKind::Index { object, .. } => root = object,
                ExprKind::Group(inner) => root = inner,
                _ => break,
            }
        }
        let ExprKind::Ident(name) = &root.node else {
            return None;
        };
        if std::ptr::eq(root, target) {
            return None;
        }
        let variable = env.lookup(name)?;
        let ty = variable.ty.as_ref()?;
        let root_indirect = match self.resolve_type_aliases(ty) {
            TypeKind::Ref { .. } | TypeKind::MutRef { .. } | TypeKind::RawPtr { .. } | TypeKind::Slice { .. } => true,
            TypeKind::Named { name, type_args } => {
                type_args.is_empty() && self.current_generic_params.iter().flatten().any(|parameter| *parameter == name)
            }
            _ => false,
        };
        let local = !indirect && !root_indirect;
        local.then(|| name.clone())
    }

    /// The place a call can store views through: `&place!`, or an existing
    /// exclusive reference (`h` of type `&Array[str]!`).
    fn bc_exclusive_address_argument<'a>(&self, argument: &'a Expr) -> Option<&'a Expr> {
        if let ExprKind::Unary { op: UnaryOpKind::RefMut, expr: target } = &argument.node {
            return Some(target);
        }
        self.bc_annotated_type(argument)
            .is_some_and(|ty| matches!(self.resolve_type_aliases(&ty), TypeKind::MutRef { .. }))
            .then_some(argument)
    }

    /// The type parameter each argument of a call points at, for a direct
    /// call of a function that knows nothing of its type parameters: none is
    /// bounded but by `Copy`, and every parameter is a `&T!` or `&T` of one.
    /// Safe code of such a function can only move and copy whole `T` values
    /// between its arguments (plan C20fm). So can a method whose receiver
    /// holds no view and nowhere to keep one (plan C20jq); the types are
    /// those of the arguments after it.
    fn bc_opaque_parameter_types(&self, call: &Expr) -> Option<Vec<String>> {
        let (receiver, args, named_args) = match &call.node {
            ExprKind::Call { args, named_args, .. } => (None, args, named_args),
            ExprKind::MethodCall { object, args, named_args, .. } => (Some(object), args, named_args),
            _ => return None,
        };
        let callee = self.bc_resolved_call_name(call)?;
        if !named_args.is_empty() || !self.bc_resolved_direct_call(call) {
            return None;
        }
        let symbol = self.resolve_symbol(callee)?;
        let receivers = usize::from(receiver.is_some());
        if symbol.unsafe_fn || symbol.params.len() != receivers + args.len() {
            return None;
        }
        if let Some(receiver) = receiver {
            let ty = match self.resolve_type_aliases(&self.bc_annotated_type(receiver)?) {
                TypeKind::Ref { inner } | TypeKind::MutRef { inner } => self.resolve_type_aliases(&inner.node),
                ty => ty,
            };
            if !self.bc_holds_nothing_borrowed(&ty) {
                return None;
            }
        }
        let bounds = self.bounds_of_callable(callee);
        let bounded = |name: &str| bounds.iter().any(|(param, bound)| param == name && bound != "Copy");
        symbol
            .params
            .iter()
            .skip(receivers)
            .map(|param| match param {
                TypeKind::Ref { inner } | TypeKind::MutRef { inner } => match &inner.node {
                    TypeKind::Named { name, type_args }
                        if type_args.is_empty() && symbol.generic_params.contains(name) && !bounded(name) =>
                    {
                        Some(name.clone())
                    }
                    _ => None,
                },
                _ => None,
            })
            .collect()
    }

    /// Whether a value of `ty` is no reference, view or raw pointer and holds
    /// none (nor a `fn` or `dyn` that may hide one).
    pub(super) fn bc_holds_nothing_borrowed(&self, ty: &TypeKind) -> bool {
        // `bytes` is a view of static data today; kept out in case a safe
        // API ever borrows one from an argument.
        !matches!(
            ty,
            TypeKind::Ref { .. } | TypeKind::MutRef { .. } | TypeKind::RawPtr { .. } | TypeKind::Str | TypeKind::Bytes
        ) && !self.bc_may_hold_borrowed_views(ty)
    }

    /// Whether the local `place` of type `&str` holds the text of a literal
    /// (`var s = "a"`) and not the address of a `str` variable: that one is
    /// a loan its holder keeps.
    fn bc_is_literal_text(&self, place: &Expr, env: &MoveEnv) -> bool {
        let text = self.bc_annotated_type(place).is_some_and(|ty| {
            matches!(self.resolve_type_aliases(&ty), TypeKind::Ref { inner }
                if matches!(self.resolve_type_aliases(&inner.node), TypeKind::Str))
        });
        text && env.loop_depth == 0
            && matches!(&strip_groups(place).node, ExprKind::Ident(name)
                if env.lookup(name).is_some_and(|var| {
                    var.view_origins.is_empty()
                        && !env.loan_holders.values().flatten().any(|(holder, _)| *holder == var.binding)
                }))
    }

    /// The values a call with `bc_opaque_parameter_types` may store through
    /// its argument at `position`: the places of the same type parameter
    /// lent beside it. `None` when an argument is no `&place`, or its value
    /// is or holds an exclusive capability, which the target would take over.
    fn bc_opaque_store_sources<'e>(
        &self,
        position: usize,
        arguments: &[&'e Expr],
        types: &[String],
        env: &MoveEnv,
    ) -> Option<Vec<&'e Expr>> {
        arguments
            .iter()
            .zip(types)
            .enumerate()
            .filter(|(other, (_, ty))| *other == position || **ty == types[position])
            .map(|(other, (argument, _))| {
                let ExprKind::Unary { op: UnaryOpKind::Ref | UnaryOpKind::RefMut, expr: place } =
                    &strip_groups(argument).node
                else {
                    return None;
                };
                let ty = self.resolve_type_aliases(&self.bc_annotated_type(place)?);
                let lent = (matches!(ty, TypeKind::Ref { .. } | TypeKind::MutRef { .. }) && !self.bc_is_literal_text(place, env))
                    || self.bc_reaches_exclusive_reference(&ty);
                (!lent).then_some((other, place.as_ref()))
            })
            .collect::<Option<Vec<_>>>()
            .map(|places| places.into_iter().filter(|(other, _)| *other != position).map(|(_, place)| place).collect())
    }

    fn bc_record_stored_views(
        &mut self,
        target: &Expr,
        origins: BTreeSet<ViewOrigin>,
        sources: &[&Expr],
        env: &mut MoveEnv,
    ) {
        self.bc_record_views_in(target, origins, sources, false, env);
    }

    /// `bc_record_stored_views`; `replaced`: the store replaces the value of
    /// `target` (`b.r = &w`) and does not go behind it (`b.r.push(&w)`).
    fn bc_record_views_in(
        &mut self,
        target: &Expr,
        origins: BTreeSet<ViewOrigin>,
        sources: &[&Expr],
        replaced: bool,
        env: &mut MoveEnv,
    ) {
        if origins.is_empty() {
            return;
        }
        let exclusive = self.bc_exclusive_roots(sources, env);
        self.bc_note_exclusive_captures(&exclusive, env);
        // Only storage that can hold borrowed views matters: `self.stream`
        // (a socket) cannot keep a view although `self` is a reference.
        let holds = |ty: TypeKind| match self.resolve_type_aliases(&ty) {
            TypeKind::Ref { inner } | TypeKind::MutRef { inner } => {
                self.bc_may_hold_borrowed_views(&inner.node)
            }
            other => self.bc_may_hold_borrowed_views(&other),
        };
        // A field or element of reference type (`out.r`) is itself a borrow
        // (D-037); through a reference variable the referent decides.
        // A reference slot reached by a dereference (`*p = v` with `p:
        // &(&T)!`) is a borrow too (C18 re-audit 2026-12-22).
        let projected = matches!(
            strip_groups(target).node,
            ExprKind::Field { .. } | ExprKind::Index { .. } | ExprKind::Unary { op: UnaryOpKind::Deref, .. }
        );
        let reference_place = projected
            && self.bc_annotated_type(target).is_some_and(|ty| {
                matches!(self.resolve_type_aliases(&ty), TypeKind::Ref { .. } | TypeKind::MutRef { .. })
            });
        if !reference_place && self.bc_annotated_type(target).is_some_and(|ty| !holds(ty)) {
            return;
        }
        // Whether the store lands behind a reference on the way to the
        // root, rather than in the root's own storage.
        let mut through_reference = false;
        // The same for a reference other than the root variable itself.
        let mut through_held_reference = false;
        let mut root = target;
        loop {
            let indirect = !(replaced && std::ptr::eq(root, target)) && self.bc_reaches_storage_indirectly(root, true);
            through_reference |= indirect;
            through_held_reference |= indirect && !matches!(root.node, ExprKind::Ident(_) | ExprKind::Group(_));
            match &root.node {
                ExprKind::Field { object, .. } | ExprKind::Index { object, .. } => root = object,
                ExprKind::Unary { op: UnaryOpKind::Deref, expr: inner } => {
                    through_reference = true;
                    root = inner;
                }
                ExprKind::Group(inner) | ExprKind::Unary { expr: inner, .. } => root = inner,
                _ => break,
            }
        }
        let ExprKind::Ident(name) = &root.node else {
            // A temporary holder (`keep(wrap(&rr!), &x)`, `*id(&m.a!) = x`):
            // the store lands in what its exclusive references reach.
            let owners: Vec<OwnerRoot> = self
                .bc_exclusive_roots(&[root], env)
                .into_iter()
                .filter(|owner| env.root(owner).and_then(|var| var.ty.clone()).is_some_and(&holds))
                .collect();
            for owner in owners {
                if let Some(parameter) = self.bc_parameter_viewed_and_held(&owner.name, &origins, sources, env) {
                    self.bc_reject_view_of_its_holder(&parameter, target.span);
                    return;
                }
                self.bc_note_holder_store(&owner.name, &origins, env);
                self.bc_record_stored_views_at(&owner.name, target.span, origins.clone(), &exclusive, true, env);
            }
            return;
        };
        if !env
            .lookup(name)
            .and_then(|var| var.ty.clone())
            .is_some_and(holds)
        {
            return;
        }
        // `h.items.push(&h.x)`: writing `h.x` (or moving `h`) later would
        // change or free what the stored reference points to.
        let container = env.owner_root(name).map(|owner| owner.binding);
        if origins
            .iter()
            .any(|origin| matches!(origin, ViewOrigin::Owner(owner) if Some(owner.binding) == container))
        {
            self.bc_reject_view_of_its_holder(name, target.span);
            return;
        }
        // The same through a parameter: `fn link(w: &W!) { const r = &w.i!;
        // set(r, w.s.as_str()); }`, `set(&w.i!, &w.s)`. What was copied out of
        // a field of `w` (`set(r, w.name)`) points where the field does.
        if let Some(parameter) = self.bc_parameter_viewed_and_held(name, &origins, sources, env) {
            self.bc_reject_view_of_its_holder(&parameter, target.span);
            return;
        }
        let own_reference = env.lookup(name).is_some_and(|variable| {
            variable.view_origins.iter().any(|origin| {
                matches!(origin, ViewOrigin::Parameter { reference_root: Some(root), .. } if root.binding == variable.binding)
            })
        });
        if through_held_reference || (through_reference && !own_reference) {
            self.bc_note_holder_store(name, &origins, env);
        }
        self.bc_record_stored_views_at(name, target.span, origins, &exclusive, through_reference, env);
    }

    /// Whether `source` may view the own storage of the parameter `root`: it
    /// mentions `root` other than to copy a view out of it, or a variable
    /// that holds a loan of `root`. A variable without one holds only what
    /// was copied out (`const r = a[0]; a.push(r)`).
    fn bc_may_view_storage_of(&self, source: &Expr, root: &OwnerRoot, env: &MoveEnv) -> bool {
        if self.bc_is_copied_out_of(source, root.binding, env) {
            return false;
        }
        // A text never lies in a value that owns none (`*b.r = a.v` of `b: H`
        // with `H { r: &str!, v: str }`).
        if self.bc_text_lies_outside(source, root.binding, &root.name, env) {
            return false;
        }
        let statement = self.bc_stmt_liveness.last().and_then(|(span, _)| *span);
        let mut lenders: Vec<Option<&BTreeSet<(BindingId, String)>>> = Vec::new();
        if let Some(variable) = env.root(root) {
            for (exclusive, loan) in [(false, variable.shared_borrow), (true, variable.exclusive_borrow)] {
                let Some(loan) = loan else {
                    continue;
                };
                match env.loan_holders.get(&(root.binding, exclusive)) {
                    Some(holders) if !holders.iter().any(|(holder, _)| holder.is_loop_iterable()) => lenders.push(Some(holders)),
                    // A loan that this very statement took is none of an
                    // earlier variable's.
                    None if statement.is_some_and(|at| at.start <= loan.at.start && loan.at.end <= at.end) => {}
                    _ => lenders.push(None),
                }
            }
        }
        let mut names = Vec::new();
        super::typecheck::collect_expr_identifiers(source, &mut names);
        names.iter().filter_map(|name| env.lookup(name)).any(|variable| {
            variable.binding == root.binding
                || variable.views_targets.contains(&root.binding)
                || lenders.iter().any(|holders| {
                    holders.is_none_or(|holders| holders.iter().any(|(holder, _)| *holder == variable.binding))
                })
        })
    }

    /// Whether `value` is a text and the variable `name` neither owns nor
    /// reaches any, so that the text does not lie in it.
    fn bc_text_lies_outside(&self, value: &Expr, binding: BindingId, name: &str, env: &MoveEnv) -> bool {
        self.bc_annotated_type(value).is_some_and(|ty| self.bc_is_text(&ty))
            && env
                .lookup(name)
                .filter(|variable| variable.binding == binding)
                .and_then(|variable| variable.ty.as_ref())
                .is_some_and(|ty| !self.bc_may_reach_text(&self.bc_through_reference(ty)))
    }

    /// Whether `value` is a text or reference read out of a field or element
    /// of the variable `binding` (`w.name`, `w.list.get_ref(0).t`): it points
    /// where the field does, never into `w` itself. One read out of anything
    /// else may be a view of `w` (`[w.s.as_str()][0]`, `R { x: w.s.as_str()
    /// }.x`, the result of a user `index`; batch 24 review).
    fn bc_is_copied_out_of(&self, value: &Expr, binding: BindingId, env: &MoveEnv) -> bool {
        let value = strip_casts(value);
        if !matches!(value.node, ExprKind::Field { .. } | ExprKind::Index { .. })
            || self.bc_is_user_index(value)
            || !self.bc_annotated_type(value).is_some_and(|ty| {
                matches!(self.resolve_type_aliases(&ty), TypeKind::Ref { .. } | TypeKind::MutRef { .. } | TypeKind::Str)
            })
        {
            return false;
        }
        let mut place = value;
        loop {
            place = match &strip_casts(place).node {
                ExprKind::Ident(name) => return env.lookup(name).is_some_and(|variable| variable.binding == binding),
                ExprKind::Field { object, .. } => object,
                ExprKind::Unary { op: UnaryOpKind::Deref, expr: inner } => inner,
                // An accessor returns a reference to a part of its receiver.
                ExprKind::Index { object, .. } | ExprKind::MethodCall { object, .. }
                    if (matches!(strip_casts(place).node, ExprKind::Index { .. })
                        && !self.bc_is_user_index(strip_casts(place)))
                        || self.bc_annotated_type(place).is_some_and(|ty| {
                            matches!(self.resolve_type_aliases(&ty), TypeKind::Ref { .. } | TypeKind::MutRef { .. })
                        }) =>
                {
                    object
                }
                _ => return false,
            };
        }
    }

    fn bc_reject_view_of_its_holder(&mut self, name: &str, at: Span) {
        self.push_error(at, "S10", format!("cannot store a view of or reference to `{name}` inside `{name}` itself"));
    }

    /// The reference parameter whose own storage `origins` name and into which
    /// a store through the other variable `holder` goes.
    fn bc_parameter_viewed_and_held(
        &self,
        holder: &str,
        origins: &BTreeSet<ViewOrigin>,
        sources: &[&Expr],
        env: &MoveEnv,
    ) -> Option<String> {
        let variable = env.lookup(holder)?;
        // Only an exclusive reference taken from a `&T!` parameter leads into
        // it; a local array of views of the parameter does not.
        if variable.ty.as_ref().is_some_and(|ty| !self.bc_reaches_exclusive_reference(ty)) {
            return None;
        }
        let exclusive = |root: &OwnerRoot| {
            env.root(root)
                .and_then(|parameter| parameter.ty.as_ref())
                .is_none_or(|ty| matches!(self.resolve_type_aliases(ty), TypeKind::MutRef { .. }))
        };
        origins.iter().find_map(|origin| match origin {
            ViewOrigin::Parameter { reference_root: Some(root), .. }
                if exclusive(root)
                    && variable.view_origins.iter().any(|held| same_origin_any_field(held, origin))
                    && sources.iter().any(|source| {
                        if variable.binding == root.binding {
                            self.bc_may_view_storage_of(source, root, env)
                        } else {
                            !self.bc_is_copied_out_of(source, root.binding, env)
                        }
                    }) =>
            {
                Some(root.name.clone())
            }
            _ => None,
        })
    }

    /// Record `origins` stored into the local `name` (see
    /// `bc_record_stored_views`). `through_reference`: the store lands
    /// behind a reference (or a slice, pointer, type parameter) reached
    /// from `name`, not in `name`'s own storage.
    fn bc_record_stored_views_at(
        &mut self,
        name: &str,
        at: Span,
        origins: BTreeSet<ViewOrigin>,
        exclusive: &BTreeSet<OwnerRoot>,
        through_reference: bool,
        env: &mut MoveEnv,
    ) {
        let container_ty = env.lookup(name).and_then(|variable| variable.ty.clone());
        let mut origins = self.bc_without_reference_slots(origins, container_ty.as_ref(), env);
        // A text variable takes a text, no reference that lies beside it.
        let nothing = BTreeSet::new();
        let mut exclusive = exclusive;
        if container_ty.as_ref().is_some_and(|ty| self.bc_is_text(ty)) {
            origins = self.bc_text_origins(origins, env);
            exclusive = &nothing;
        }
        // `const r = &w.i!; set(r, w.s.as_str())` stores the view into `w`.
        let container = env.owner_root(name).map(|owner| owner.binding);
        if origins.iter().any(|origin| matches!(origin, ViewOrigin::Owner(owner) if Some(owner.binding) == container)) {
            self.bc_reject_view_of_its_holder(name, at);
            return;
        }
        let mut current = env
            .lookup(name)
            .map(|var| var.view_origins.clone())
            .unwrap_or_default();
        // Storage reached through a parameter outlives this call, so it may
        // not keep views of the call's own owners or temporaries. A store
        // into a variable's own storage (`parts.push(x)` of a local
        // `Array[str]` already holding a view of a parameter) lands in this
        // call's storage: its escapes are checked where it escapes (batch 5
        // review round 2: the `join` pattern was rejected).
        let parameter_root = through_reference
            && current
                .iter()
                .any(|origin| matches!(origin, ViewOrigin::Parameter { .. }));
        if let Some(callable) = self.current_function.last().cloned() {
            for target_slot in current.iter().filter_map(|origin| match origin {
                ViewOrigin::Parameter { slot, closure: false, .. } => Some(*slot),
                _ => None,
            }) {
                for source_slot in origins.iter().filter_map(|origin| match origin {
                    ViewOrigin::Parameter { slot, closure: false, .. } => Some(*slot),
                    _ => None,
                }) {
                    if source_slot != target_slot {
                        self.param_view_stores
                            .entry(callable.clone())
                            .or_default()
                            .insert((target_slot, source_slot));
                    }
                }
            }
        }
        // Through a closure's own parameters, an outer owner the closure
        // does not capture outlives every call of it: the closure holds a
        // view of it (`const v = s.as_str(); |a| a.push(v)`), which its
        // callers keep borrowed. Its captures and by-value parameters die
        // with the environment or the call (plan C20bc).
        let closure_parameter_root = parameter_root
            && current
                .iter()
                .all(|origin| !matches!(origin, ViewOrigin::Parameter { closure: false, .. }));
        let outlives_closure = |root: &OwnerRoot| {
            closure_parameter_root
                && env.capture_boundary.is_some_and(|boundary| root.scope_depth < boundary)
                && !env.closure_captures.contains(&root.name)
        };
        if parameter_root
            && let Some(local) = origins.iter().find_map(|origin| match origin {
                ViewOrigin::Owner(root) if outlives_closure(root) => None,
                ViewOrigin::Owner(root) => Some(root.name.clone()),
                ViewOrigin::Temporary => Some("a temporary".to_string()),
                _ => None,
            })
        {
            self.push_error(
                at,
                "S10",
                format!(
                    "cannot store a view of `{local}` through `{name}`: it would outlive this call"
                ),
            );
            return;
        }
        // A view of a temporary owner (`a.push(mk().as_str())`) dies with the
        // statement; the container would keep it (use after free).
        if origins.contains(&ViewOrigin::Temporary) {
            self.push_error(
                at,
                "S10",
                format!("cannot store a view of a temporary owner in `{name}`; keep the owner in a local binding"),
            );
            return;
        }
        self.bc_reject_views_in_drop_hook_value(container_ty.as_ref(), &origins, at);
        // The owners stay borrowed as long as the container is in scope, like
        // a `const view = owner.as_str()` binding.
        let depth = env.binding_depth(name).unwrap_or(0);
        for origin in &origins {
            if let Some(root) = origin.storage_root() {
                if let Some(holder) = container {
                    self.bc_stored_loans.insert((root.binding, (holder, name.to_string())));
                }
                env.extend_holder_loan(root, exclusive.iter().any(|candidate| candidate.binding == root.binding), at, depth);
            }
        }
        // A capability moved in from another holder (`v.r = w.r`) freezes it.
        for root in exclusive {
            env.extend_holder_loan(root, true, at, depth);
        }
        // A holder's exclusive references reach other locals (`w.r` = `&rr!`):
        // a store through the holder lands there too, and outlives the
        // holder (`keep(w, &x)` moves `w` but `rr` keeps `&x`).
        let reached: Vec<OwnerRoot> = current
            .iter()
            .filter_map(|origin| match origin {
                ViewOrigin::Owner(owner) if owner.name != name => Some(owner.clone()),
                _ => None,
            })
            .filter(|owner| env.root(owner).is_some_and(|var| var.exclusive_borrow.is_some()))
            .collect();
        current.extend(origins.iter().cloned());
        env.set_view_origins(name, current);
        for owner in reached {
            let already = env
                .root(&owner)
                .is_some_and(|var| origins.iter().all(|origin| var.view_origins.contains(origin)));
            if !already {
                self.bc_record_stored_views_at(&owner.name, at, origins.clone(), exclusive, true, env);
            }
        }
    }

    fn bc_has_explicit_exclusive_receiver(&self, expr: &Expr) -> bool {
        let resolved = self
            .latest_annotation(expr.span)
            .and_then(|annotation| annotation.declared_fn());
        resolved.is_some_and(|name| self.explicit_exclusive_receiver_methods.contains(name))
            // A `dyn` call has no implementation to resolve: its trait's
            // signature decides (`self: &Self!` writes; plan C20u).
            || self.bc_dynamic_trait_signature(expr).is_some_and(|signature| {
                signature.has_explicit_receiver && matches!(signature.params.first(), Some(TypeKind::MutRef { .. }))
            })
    }

    /// `source` is the receiver of the method call `call`, which borrows
    /// it implicitly (`d.reg(..)` with `self: &P` on an owned `d`).
    /// So does `b[i]` of a user `index`.
    fn bc_is_implicit_receiver_borrow(&self, call: &Expr, source: &Expr) -> bool {
        let (ExprKind::MethodCall { object, .. } | ExprKind::Index { object, .. }) = &call.node else {
            return false;
        };
        std::ptr::eq(object.as_ref(), source)
            && !self.bc_has_consuming_receiver(call)
            && self.bc_annotated_type(object).is_some_and(|ty| {
                !matches!(
                    self.resolve_type_aliases(&ty),
                    TypeKind::Ref { .. } | TypeKind::MutRef { .. } | TypeKind::RawPtr { .. }
                )
            })
    }

    /// Whether the reference a method call returns can point into the storage
    /// of its receiver: a `&W` never points into a struct with no `W` in it
    /// (`q[0].get()` of `R { r: &W }` returns what `r` refers to).
    fn bc_result_may_address_receiver(&self, call: &Expr, object: &Expr) -> bool {
        let (Some(result), Some(receiver)) = (self.bc_annotated_type(call), self.bc_annotated_type(object)) else {
            return true;
        };
        self.bc_value_may_address(&result, &receiver, &mut HashSet::new())
    }

    /// Whether a reference that a `value` is or holds (`Option[&C]`, a struct
    /// with a `&C` field) can point into the storage of a `receiver` value.
    fn bc_value_may_address(&self, value: &TypeKind, receiver: &TypeKind, visiting: &mut HashSet<String>) -> bool {
        let value = self.resolve_type_aliases(value);
        match &value {
            TypeKind::Ref { .. } | TypeKind::MutRef { .. } => self.bc_reference_may_address(&value, receiver),
            TypeKind::Void => false,
            _ if control_flow::is_plain_scalar(&value) => false,
            TypeKind::Array { elem_ty, .. } => self.bc_value_may_address(&elem_ty.node, receiver, visiting),
            TypeKind::Named { name, type_args } if matches!(name.as_str(), "Option" | "Result" | "Array") => {
                type_args.iter().any(|argument| self.bc_value_may_address(&argument.node, receiver, visiting))
            }
            TypeKind::Named { name, .. } if name == "String" => false,
            TypeKind::Named { name, type_args } if type_args.is_empty() => {
                let Some(fields) = self.struct_defs.get(name) else {
                    return true;
                };
                visiting.insert(name.clone())
                    && fields.iter().any(|(_, field)| self.bc_value_may_address(field, receiver, visiting))
            }
            _ => true,
        }
    }

    /// Whether the reference a method call returns neither points into its
    /// receiver nor can be changed through it: the receiver is a value that
    /// reaches no exclusive reference, raw pointer or unknown type.
    fn bc_result_passes_receiver_by(&self, call: &Expr, object: &Expr) -> bool {
        self.bc_is_implicit_receiver_borrow(call, object)
            && !self.bc_result_may_address_receiver(call, object)
            && self
                .bc_annotated_type(object)
                .is_some_and(|ty| !self.bc_reaches_exclusive_reference(&ty))
    }

    /// `bc_result_may_address_receiver` for `object[..]` of a user `Index`.
    fn bc_user_index_may_address(&self, object: &Expr) -> bool {
        let Some(container) = self.bc_annotated_type(object) else {
            return true;
        };
        let owner = match self.resolve_type_aliases(&container) {
            TypeKind::Ref { inner } | TypeKind::MutRef { inner } => self.resolve_type_aliases(&inner.node),
            other => other,
        };
        let TypeKind::Named { name, .. } = &owner else {
            return true;
        };
        self.resolve_symbol(&format!("{name}.index"))
            .and_then(|symbol| symbol.ty)
            .is_none_or(|result| self.bc_reference_may_address(&result, &owner))
    }

    /// Whether a reference of type `result` can point into the storage of a
    /// `receiver` value.
    fn bc_reference_may_address(&self, result: &TypeKind, receiver: &TypeKind) -> bool {
        let (TypeKind::Ref { inner } | TypeKind::MutRef { inner }) = self.resolve_type_aliases(result) else {
            return true;
        };
        let referent = self.resolve_type_aliases(&inner.node);
        // An open type (`&U` of a generic body) or a trait object may be any
        // part of the receiver (batch 20 review: `a.push(o.pick(t))` of an
        // `Array[&U]` kept a dead `o`).
        let mut element = &referent;
        while let TypeKind::Array { elem_ty, .. } | TypeKind::Slice { elem_ty } = element {
            element = &elem_ty.node;
        }
        if matches!(element, TypeKind::Dyn { .. }) || self.mentions_unknown_type_name(element) {
            return true;
        }
        self.bc_storage_may_contain(receiver, &referent, &mut HashSet::new(), &mut 4096)
    }

    /// Whether the storage of a `container` value, or storage it owns, may
    /// hold a `wanted` value. Unknown types may.
    fn bc_storage_may_contain(
        &self,
        container: &TypeKind,
        wanted: &TypeKind,
        visiting: &mut HashSet<String>,
        budget: &mut usize,
    ) -> bool {
        if *budget == 0 {
            return true;
        }
        *budget -= 1;
        let container = self.resolve_type_aliases(container);
        if container.to_string() == wanted.to_string() {
            return true;
        }
        match &container {
            // A reference or view field is an address: what it points at is
            // no part of the value.
            TypeKind::Ref { .. } | TypeKind::MutRef { .. } => false,
            ty if is_scalar_kind(ty) => false,
            TypeKind::Array { elem_ty, .. } => self.bc_storage_may_contain(&elem_ty.node, wanted, visiting, budget),
            TypeKind::Named { name, type_args } if name == "Option" || name == "Result" => {
                type_args.iter().any(|argument| self.bc_storage_may_contain(&argument.node, wanted, visiting, budget))
            }
            TypeKind::Named { name, type_args } => {
                let (Some(fields), true) = (self.struct_defs.get(name), type_args.is_empty()) else {
                    return true;
                };
                if !visiting.insert(name.clone()) {
                    return false;
                }
                fields.iter().any(|(_, field)| self.bc_storage_may_contain(field, wanted, visiting, budget))
            }
            _ => true,
        }
    }

    /// What the result of the method call `call` may borrow from its receiver
    /// `object`. A `&self` method lends the receiver's own storage even when
    /// that is a `Copy` value (`e.a.xr()` returning `&self.x`), which owns
    /// nothing a view could point into and so has no owner origin of its own
    /// (plan C20ho: the reference outlived `e`).
    fn bc_lent_receiver_origins(&self, call: &Expr, object: &Expr, env: &MoveEnv) -> BTreeSet<ViewOrigin> {
        if self.bc_reads_stored_reference(object) {
            return self.bc_referent_view_origins(object, env);
        }
        let mut origins = self.bc_owner_origins(object, env);
        // `(&p).me()`: the reference itself says what it borrows (batch 19
        // review: `p` of a `Copy` type owns nothing and was left out).
        if !matches!(strip_casts(object).node, ExprKind::Ident(_))
            && self.bc_annotated_type(object).is_some_and(|ty| {
                matches!(self.resolve_type_aliases(&ty), TypeKind::Ref { .. } | TypeKind::MutRef { .. })
            })
        {
            origins.extend(self.bc_referent_view_origins(object, env));
        }
        if self.bc_is_implicit_receiver_borrow(call, object)
            && self.bc_result_may_address_receiver(call, object)
            && self.bc_annotated_type(call).is_none_or(|ty| {
                // A closure may hold the receiver too (`ret || self.x`).
                self.bc_may_hold_storage_reference(&ty)
                    || self.bc_may_hold_borrowed_views(&ty) && !self.bc_holds_only_text_views(&ty)
            })
            && self.retention_call_summary(call).is_none_or(|retained| retained.contains(&0))
        {
            origins.extend(self.bc_lent_storage_origin(object, env));
        }
        origins
    }

    /// The storage `&place` points into, for a receiver borrowed implicitly:
    /// the locals `place` may be part of, or a temporary. Empty for a place
    /// reached through a reference, whose referent other origins name.
    fn bc_lent_storage_origin(&self, place: &Expr, env: &MoveEnv) -> BTreeSet<ViewOrigin> {
        let mut base = place;
        loop {
            if self.bc_annotated_type(base).is_some_and(|ty| {
                matches!(
                    self.resolve_type_aliases(&ty),
                    TypeKind::Ref { .. } | TypeKind::MutRef { .. } | TypeKind::RawPtr { .. } | TypeKind::Slice { .. }
                )
            }) {
                return BTreeSet::new();
            }
            base = match &base.node {
                // The copy of a text is the same view; what it borrows is the
                // value's origin, not the place's.
                _ if self.bc_is_text_element_copy(base) => return BTreeSet::new(),
                _ if self.bc_is_index_value(base) || self.bc_is_element_copy(base) => {
                    return BTreeSet::from([ViewOrigin::Temporary]);
                }
                ExprKind::Group(inner) => inner,
                ExprKind::Field { object, .. } | ExprKind::Index { object, .. } => object,
                _ => break,
            };
        }
        match &base.node {
            ExprKind::Ident(name) => env
                .owner_root(name)
                .map(|owner| ViewOrigin::Owner(OwnerRoot { field: self.bc_root_field(place, env), ..owner }))
                .into_iter()
                .collect(),
            ExprKind::Unary { op: UnaryOpKind::Deref, .. } => BTreeSet::new(),
            _ => {
                let mut yielded = YieldedStorage::default();
                self.bc_yielded_storage(base, &mut Vec::new(), &mut yielded);
                yielded
                    .roots
                    .iter()
                    .filter_map(|name| env.owner_root(name).map(ViewOrigin::Owner))
                    .chain(yielded.temporary.then_some(ViewOrigin::Temporary))
                    .collect()
            }
        }
    }

    /// A field or element that only a copy of it can be borrowed from: one of
    /// an `Array`, or a C field narrower than a word (batch 20 review: the
    /// copy's register outlived `cc.x.me()`).
    fn bc_is_element_copy(&self, expr: &Expr) -> bool {
        self.bc_is_array_index_copy(expr) || self.bc_is_narrow_c_field(expr)
    }

    fn bc_is_text_element_copy(&self, expr: &Expr) -> bool {
        self.bc_is_array_index_copy(expr)
            && self.bc_annotated_type(expr).is_some_and(|ty| matches!(self.resolve_type_aliases(&ty), TypeKind::Str))
    }

    fn bc_is_narrow_c_field(&self, expr: &Expr) -> bool {
        let ExprKind::Field { object, name } = &expr.node else {
            return false;
        };
        let owner = self.bc_annotated_type(object).map(|ty| match self.resolve_type_aliases(&ty) {
            TypeKind::Ref { inner } | TypeKind::MutRef { inner } | TypeKind::RawPtr { inner, .. } => {
                self.resolve_type_aliases(&inner.node)
            }
            other => other,
        });
        let Some(TypeKind::Named { name: owner, .. }) = owner else {
            return false;
        };
        if !self.repr_c_structs.contains(&owner) {
            return false;
        }
        let word = self.bc_annotated_type(expr).is_some_and(|ty| {
            !matches!(
                self.resolve_type_aliases(&ty),
                TypeKind::Bool
                    | TypeKind::Int8
                    | TypeKind::Int16
                    | TypeKind::Int32
                    | TypeKind::Uint8
                    | TypeKind::Uint16
                    | TypeKind::Uint32
                    | TypeKind::Float16
                    | TypeKind::Float32
                    | TypeKind::Array { .. }
            )
        });
        let widths = self.struct_field_bit_widths.get(&owner).into_iter().flatten();
        !word || widths.into_iter().any(|(field, width)| field == name && width.is_some())
    }

    /// `q[i]` of an `Array[T]`: `[]` copies the element out, so a borrow of
    /// it is one of the copy (plan C20jx); `get_ref` lends the element.
    fn bc_is_array_index_copy(&self, expr: &Expr) -> bool {
        let ExprKind::Index { object, .. } = &expr.node else {
            return false;
        };
        self.bc_annotated_type(object).is_some_and(|ty| {
            let container = match self.resolve_type_aliases(&ty) {
                TypeKind::Ref { inner } | TypeKind::MutRef { inner } => self.resolve_type_aliases(&inner.node),
                other => other,
            };
            matches!(container, TypeKind::Named { name, .. } if name == "Array")
        })
    }

    /// The trait method a call on a `dyn Trait` receiver (also through a
    /// reference) dispatches to.
    fn bc_dynamic_trait_signature(&self, expr: &Expr) -> Option<&crate::semantic::types::TraitMethodSignature> {
        let ExprKind::MethodCall { method, .. } = &expr.node else {
            return None;
        };
        let trait_name = self.bc_dynamic_trait_name(expr)?;
        self.bc_trait_signature(&trait_name, method)
    }

    /// The trait of a method call on a `dyn Trait` receiver (also through a
    /// reference).
    fn bc_dynamic_trait_name(&self, expr: &Expr) -> Option<String> {
        let ExprKind::MethodCall { object, .. } = &expr.node else {
            return None;
        };
        let mut ty = self.resolve_type_aliases(&self.bc_annotated_type(object)?);
        while let TypeKind::Ref { inner } | TypeKind::MutRef { inner } = ty {
            ty = self.resolve_type_aliases(&inner.node);
        }
        match ty {
            TypeKind::Dyn { trait_name } => Some(trait_name),
            _ => None,
        }
    }

    fn bc_trait_signature(&self, trait_name: &str, method: &str) -> Option<&crate::semantic::types::TraitMethodSignature> {
        let short = trait_name.rsplit('.').next().unwrap_or(trait_name);
        self.trait_method_signatures
            .get(trait_name)
            .or_else(|| self.trait_method_signatures.get(short))
            .and_then(|methods| methods.get(method))
    }

    /// A trait method call whose implementations are not a closed set (a
    /// `dyn` receiver in a program with QZI dependencies, a trait-bounded
    /// generic receiver): the union of the store summaries of every
    /// implementation the program contains, or, when one has no summary (an
    /// uncertified QZI body), every argument stored through each exclusive
    /// slot, the `self: &Self!` receiver and `&T!` parameters (plan C20v,
    /// C20w). Returns the (target, source) slot pairs, the slots whose
    /// exclusive capability the target keeps, and the slots' arguments.
    #[allow(clippy::type_complexity)]
    fn bc_open_trait_call_stores<'e>(
        &self,
        call: &'e Expr,
    ) -> Option<(Vec<(usize, usize)>, BTreeSet<usize>, Vec<Vec<&'e Expr>>)> {
        let (object, method, args) = match &call.node {
            ExprKind::MethodCall { object, method, args, named_args, .. } if named_args.is_empty() => (object, method.as_str(), args),
            // `c[i]` calls `c.index(i)`.
            ExprKind::Index { object, indices } => (object, "index", indices),
            _ => return None,
        };
        let (trait_name, signature) = match self.bc_dynamic_trait_name(call) {
            Some(trait_name) => {
                let signature = self.bc_trait_signature(&trait_name, method)?;
                (trait_name, signature)
            }
            None => {
                let bound = self.bc_bound_trait_for_method(object, method)?;
                let signature = self.bc_trait_signature(&bound, method)?;
                (bound, signature)
            }
        };
        if !signature.has_explicit_receiver {
            return None;
        }
        let slots: Vec<Vec<&Expr>> = std::iter::once(vec![object.as_ref()])
            .chain(args.iter().map(|argument| vec![argument]))
            .collect();
        let short = trait_name.rsplit('.').next().unwrap_or(&trait_name);
        let mut implementations: Vec<String> = self
            .trait_impls
            .iter()
            .filter(|(_, traits)| traits.contains(trait_name.as_str()) || traits.contains(short))
            .map(|(type_name, _)| format!("{type_name}.{method}"))
            .collect();
        implementations.sort();
        let mut stores = BTreeSet::new();
        let mut captured = BTreeSet::new();
        // With no visible implementation the stores are unknown. So are a
        // generic implementation's when an argument's type mentions its type
        // parameters: a template's `T` values carry no views, so its summary
        // misses their stores (`fn put(self: &Bx[T]!, v: T) { self.v = v; }`
        // reached through `S: Sink[str]` stored a dying view).
        let mut summarized = !implementations.is_empty();
        for implementation in &implementations {
            if self.bc_generic_argument_types(implementation) {
                summarized = false;
            } else if self.source_function_symbols.contains(implementation) {
                stores.extend(self.param_view_stores.get(implementation).cloned().unwrap_or_default());
                captured.extend(self.param_exclusive_captures.get(implementation).cloned().unwrap_or_default());
            } else if let Some(borrows) = self.certified_borrows(implementation) {
                stores.extend(borrows.stores);
                captured.extend(borrows.captured);
            } else {
                summarized = false;
            }
        }
        if !summarized {
            let exclusive: Vec<usize> = signature
                .params
                .iter()
                .enumerate()
                .filter(|(_, ty)| matches!(self.resolve_type_aliases(ty), TypeKind::MutRef { .. }))
                .map(|(slot, _)| slot)
                .filter(|slot| *slot < slots.len())
                .collect();
            for target in exclusive {
                for source in (0..slots.len()).filter(|source| *source != target) {
                    stores.insert((target, source));
                    captured.insert(source);
                }
            }
            stores.extend((0..slots.len()).map(|slot| (slot, slot)));
        }
        Some((stores.into_iter().collect(), captured, slots))
    }

    /// Whether a non-receiver parameter of generic `callable` has a type
    /// that mentions one of its type parameters (`v: T`, `xs: Array[T]`).
    fn bc_generic_argument_types(&self, callable: &str) -> bool {
        fn mentions(ty: &TypeKind, parameters: &[String]) -> bool {
            match ty {
                TypeKind::Named { name, type_args } => {
                    (type_args.is_empty() && parameters.contains(name))
                        || type_args.iter().any(|argument| mentions(&argument.node, parameters))
                }
                TypeKind::Ref { inner } | TypeKind::MutRef { inner } | TypeKind::RawPtr { inner, .. } => {
                    mentions(&inner.node, parameters)
                }
                TypeKind::Array { elem_ty, .. } | TypeKind::FlexibleArray { elem_ty } | TypeKind::Slice { elem_ty } => {
                    mentions(&elem_ty.node, parameters)
                }
                TypeKind::Fn { params, return_ty } => {
                    params.iter().any(|param| mentions(&param.node, parameters))
                        || mentions(&return_ty.node, parameters)
                }
                TypeKind::Dyn { .. } | TypeKind::Error => true,
                _ => false,
            }
        }
        let parameters = self.generic_params_for_function(callable);
        !parameters.is_empty()
            && self
                .resolve_symbol(callable)
                .is_none_or(|symbol| symbol.params.iter().skip(1).any(|ty| mentions(ty, &parameters)))
    }

    fn bc_has_consuming_receiver(&self, expr: &Expr) -> bool {
        let resolved = self
            .latest_annotation(expr.span)
            .and_then(|annotation| annotation.declared_fn());
        resolved.is_some_and(|name| self.consuming_receiver_methods.contains(name))
            || self
                .consuming_bound_calls
                .contains(&(expr.span.start, expr.span.end))
    }

    /// A contiguous-container accessor that returns its owned element by
    /// value currently lowers to a raw load, which would duplicate the
    /// element's owner. The rule is derived from the storage declaration and
    /// resolved types, rather than a container or accessor spelling. Plain
    /// elements remain readable until D-015 supplies provenance-tracked
    /// borrowed element references.
    fn bc_contiguous_element_value_type(&self, expr: &Expr, object: &Expr) -> Option<TypeKind> {
        // Index lowering has no ownership-transfer proof, even for an
        // exclusive implementation. A separate exclusive remove method may
        // transfer an element through its validated mutation contract.
        if !matches!(expr.node, ExprKind::Index { .. })
            && !self.bc_has_explicit_shared_receiver(expr)
        {
            return None;
        }
        let Some(receiver) = self.bc_annotated_type(object) else {
            return None;
        };
        let receiver = self.resolve_type_aliases(&receiver);
        let mut owner = &receiver;
        while let TypeKind::Ref { inner } | TypeKind::MutRef { inner } = owner {
            owner = &inner.node;
        }
        let TypeKind::Named { name, type_args } = owner else {
            return None;
        };
        let Some(contract) = self.contiguous_element_contracts.get(name) else {
            return None;
        };
        let Some(element) = type_args.get(contract.element_param_index) else {
            return None;
        };
        let element = self.resolve_type_aliases(&element.node);
        let result = if matches!(expr.node, ExprKind::Index { .. }) {
            // This is a rejection proof, not permission to lower borrowed
            // Index receivers. Their executable ABI still needs D-014 work.
            // Derive the result from the declaration, because indexing through
            // an alias/reference may have an unresolved expression annotation.
            if !self
                .trait_impls
                .get(name)
                .is_some_and(|traits| traits.contains("Index"))
            {
                return None;
            }
            let target = self
                .bc_resolved_call_name(expr)
                .map(str::to_owned)
                .unwrap_or_else(|| format!("{name}.index"));
            let Some(symbol) = self.resolve_symbol(&target) else {
                return None;
            };
            let Some(mut receiver) = symbol.params.first() else {
                return None;
            };
            while let TypeKind::Ref { inner } | TypeKind::MutRef { inner } = receiver {
                receiver = &inner.node;
            }
            let parameters = self
                .impl_generic_params
                .get(&target)
                .cloned()
                .unwrap_or_default();
            let mut substitution = HashMap::new();
            super::typecheck::infer_type_subst(receiver, owner, &parameters, &mut substitution);
            symbol
                .ty
                .as_ref()
                .map(|result| super::typecheck::substitute_type_kind(result, &substitution))
        } else {
            self.bc_annotated_type(expr)
        };
        result
            .as_ref()
            .filter(|result| self.resolve_type_aliases(result).to_string() == element.to_string())
            .map(|_| element)
    }

    fn bc_check_contiguous_element_value_read(&mut self, expr: &Expr, object: &Expr) {
        let Some(element) = self.bc_contiguous_element_value_type(expr, object) else {
            return;
        };
        // A template element (`T`) is decided per concrete specialization
        // below; a known owned element is rejected now.
        let template_element = matches!(&element, TypeKind::Named { name, type_args }
            if type_args.is_empty()
                && self.current_generic_params.iter().any(|scope| scope.contains(name)));
        if !template_element && self.bc_is_move_type(&element) {
            self.push_error(expr.span, "S10", "cannot read an owned contiguous-container element by value: borrow it with the element accessor (`get_ref`) or move it out with `remove`".to_string());
        } else if self
            .current_generic_params
            .last()
            .is_some_and(|parameters| !parameters.is_empty())
            && let Some(callable) = self.current_function.last()
        {
            // A template parameter is not known to be Copy. Recheck the
            // source read after its proven concrete specializations close.
            self.pending_contiguous_value_reads
                .push((callable.clone(), expr.span, element));
        }
    }

    pub(super) fn validate_contiguous_value_read_specializations(
        &mut self,
        concrete: &BTreeSet<OwnershipCallableId>,
        checkpoint: &mut impl FnMut() -> Result<(), crate::cancel::Cancelled>,
    ) -> Result<(), crate::cancel::Cancelled> {
        let mut reads: HashMap<String, Vec<(Span, TypeKind)>> = HashMap::new();
        for (callable, span, element) in &self.pending_contiguous_value_reads {
            checkpoint()?;
            reads
                .entry(callable.clone())
                .or_default()
                .push((*span, element.clone()));
        }
        let mut rejected = HashSet::new();
        let mut diagnostics = Vec::new();
        for mono in &self.monomorphizations {
            checkpoint()?;
            if !concrete.contains(&self.ownership_callable_id(&mono.fn_name, &mono.type_args)) {
                continue;
            }
            let Some(sites) = reads.get(&mono.fn_name) else {
                continue;
            };
            let parameters = self.generic_params_for_function(&mono.fn_name);
            let substitution: HashMap<_, _> = parameters
                .into_iter()
                .zip(mono.type_args.iter().cloned())
                .collect();
            for (span, element) in sites {
                checkpoint()?;
                let resolved = crate::type_resolution::resolve_type(
                    element,
                    &self.type_aliases,
                    &substitution,
                    &HashSet::new(),
                    |_| None,
                );
                match resolved {
                    Ok(element)
                        if self.bc_is_move_type(&element)
                            && rejected.insert((span.start, span.end)) =>
                    {
                        diagnostics.push(SemanticError {
                            span: *span, code: "S10",
                            message: format!("specialization `{}` cannot read an owned contiguous-container element by value: borrow it with the element accessor (`get_ref`) or move it out with `remove`", mono.mangled_name),
                        });
                    }
                    Err(error) => diagnostics.push(SemanticError {
                        span: *span,
                        code: "S14",
                        message: error.to_string(),
                    }),
                    _ => {}
                }
            }
        }
        self.errors.extend(diagnostics);
        Ok(())
    }

    /// Implicit scope cleanup is an ownership use just like an explicit
    /// `value.free()`. Keep concrete release hooks reachable for generated
    /// cleanup, including the nested owners whose cleanup it invokes.
    fn bc_record_destructor_root(&mut self, ty: &TypeKind) {
        let Some(owner) = self.current_function.last().cloned() else {
            return;
        };
        self.bc_record_destructor_roots(ty, &owner, &mut HashSet::new());
    }

    fn bc_record_destructor_roots(
        &mut self,
        ty: &TypeKind,
        owner: &str,
        visiting: &mut HashSet<String>,
    ) {
        let resolved = self.resolve_type_aliases(ty);
        // A fixed array destroys each element (`[Box[String]; 2]` released
        // the boxes with the unspecialized `Box.free`, leaking the strings:
        // plan C24).
        if let TypeKind::Array { elem_ty, .. } = &resolved {
            self.bc_record_destructor_roots(&elem_ty.node, owner, visiting);
            return;
        }
        let TypeKind::Named { name, type_args } = resolved else {
            return;
        };
        let visit_key = format!(
            "{name}[{}]",
            type_args
                .iter()
                .map(|arg| arg.node.to_string())
                .collect::<Vec<_>>()
                .join(",")
        );
        if !visiting.insert(visit_key) {
            return;
        }
        let release = format!("{name}.free");
        let element_index = self.contiguous_element_contracts
            .get(&name)
            .map(|contract| contract.element_param_index);
        if (element_index.is_some() || self.consuming_receiver_methods.contains(&release))
            && !type_args.is_empty()
        {
            let args: Vec<_> = type_args.iter().map(|argument| argument.node.clone()).collect();
            let parameters = self.generic_params_for_function(&release);
            if parameters.len() == args.len() {
                let target = crate::semantic::typecheck::mangle_monomorphized(&release, &args);
                self.record_specialization_layout(&release, &parameters, &args);
                if !self.has_monomorphization(&release, &args, &target) {
                    self.monomorphizations.push(MonomorphizationInfo {
                        fn_name: release.clone(),
                        type_args: args,
                        mangled_name: target.clone(),
                    });
                }
                self.add_dependency_edge(DependencyKind::Call, owner, &target);
            }
            if let Some(element) = element_index.and_then(|index| type_args.get(index)) {
                self.bc_record_destructor_roots(&element.node, owner, visiting);
                return;
            }
            // A generic owner's `free` may destroy values of its type
            // arguments (`Channel[T]` drops the values nobody received).
            for argument in &type_args {
                self.bc_record_destructor_roots(&argument.node, owner, visiting);
            }
        }
        // A `free` hook runs first; the fields it leaves are destroyed after
        // it (D-028), so their destructors are roots too.
        if self.repr_c_structs.contains(&name) {
            return;
        }
        let fields: Vec<TypeKind> = if let Some(fields) = self.struct_defs.get(&name) {
            fields.iter().map(|(_, ty)| ty.clone()).collect()
        } else if let Some(info) = self.enums.get(&name) {
            // The built-in `Option`/`Result` declare no payload types: their
            // payloads are their type arguments.
            if info.variant_fields.is_empty() {
                for argument in &type_args {
                    self.bc_record_destructor_roots(&argument.node, owner, visiting);
                }
                return;
            }
            info.order.iter()
                .filter_map(|variant| info.variant_fields.get(variant))
                .flatten().cloned().collect()
        } else {
            return;
        };
        let params = self
            .declared_type_parameters(&name)
            .cloned()
            .unwrap_or_default();
        let substitutions = params
            .into_iter()
            .zip(type_args.into_iter().map(|argument| argument.node))
            .collect::<HashMap<_, _>>();
        for field_ty in fields {
            let field_ty =
                crate::semantic::typecheck::substitute_type_kind(&field_ty, &substitutions);
            self.bc_record_destructor_roots(&field_ty, owner, visiting);
        }
    }

    /// A method on `p.name` borrows only that field of `p`.
    fn bc_mark_shared_receiver_loan(&mut self, object: &Expr, env: &mut MoveEnv, at: Span) {
        if let Some(name) = assignment_root_ident(object) {
            env.mark_shared_borrowed_field(name, at, self.bc_root_field(object, env));
            return;
        }
        // An `if` or `match` yielding a place lends that place, not a copy
        // (`(if c { v.a } else { u.a }).by(reset(&v!))`, plan C20hp).
        if matches!(projection_base(object).node, ExprKind::Match { .. }) && !self.bc_is_safe_reference_expr(object) {
            let mut yielded = YieldedStorage::default();
            self.bc_yielded_storage(object, &mut Vec::new(), &mut yielded);
            let depth = env.reference_loan_depth();
            for name in yielded.roots.into_iter().chain(yielded.lenders) {
                env.mark_shared_borrowed_field(name, at, None);
                // Through a reference the place lies in its referent.
                let referents = env.lookup(name).map(|variable| variable.view_origins.clone()).unwrap_or_default();
                for root in referents.iter().filter_map(ViewOrigin::storage_root) {
                    env.extend_holder_loan(root, false, at, depth);
                }
            }
        }
    }

    fn bc_receiver_is_move_type(&self, expr: &Expr) -> bool {
        self.bc_annotated_type(expr)
            .as_ref()
            .is_some_and(|ty| self.bc_is_move_type(&self.resolve_type_aliases(ty)))
    }

    /// A trait method called through `dyn Trait` takes the trait object's
    /// value unless its receiver is a reference (`self: &Self`/`&Self!`),
    /// matching codegen's receiver choice.
    fn bc_dynamic_call_consumes(&self, object: &Expr, method: &str) -> bool {
        let Some(TypeKind::Dyn { trait_name }) = self
            .bc_annotated_type(object)
            .map(|ty| self.resolve_type_aliases(&ty))
        else {
            return false;
        };
        self.trait_method_signatures
            .get(&trait_name)
            .and_then(|methods| methods.get(method))
            .is_some_and(|signature| {
                !(signature.has_explicit_receiver
                    && signature.params.first().is_some_and(|ty| {
                        matches!(
                            self.resolve_type_aliases(ty),
                            TypeKind::Ref { .. } | TypeKind::MutRef { .. }
                        )
                    }))
            })
    }

    /// Whether `object.method()` on a `dyn Trait` takes `self: &Self!`
    /// (`exclusive`) or `self: &Self`.
    fn bc_dynamic_receiver_is(&self, object: &Expr, method: &str, exclusive: bool) -> bool {
        let Some(TypeKind::Dyn { trait_name }) = self
            .bc_annotated_type(object)
            .map(|ty| self.resolve_type_aliases(&ty))
        else {
            return false;
        };
        self.trait_method_signatures
            .get(&trait_name)
            .and_then(|methods| methods.get(method))
            .is_some_and(|signature| {
                signature.has_explicit_receiver
                    && signature.params.first().is_some_and(|ty| match self.resolve_type_aliases(ty) {
                        TypeKind::MutRef { .. } => exclusive,
                        TypeKind::Ref { .. } => !exclusive,
                        _ => false,
                    })
            })
    }

    fn bc_is_dynamic_receiver(&self, expr: &Expr) -> bool {
        self.bc_annotated_type(expr)
            .as_ref()
            .is_some_and(|ty| matches!(self.resolve_type_aliases(ty), TypeKind::Dyn { .. }))
    }

    fn bc_is_safe_reference_expr(&self, expr: &Expr) -> bool {
        self.bc_annotated_type(expr).as_ref().is_some_and(|ty| {
            matches!(
                self.resolve_type_aliases(ty),
                TypeKind::Ref { .. } | TypeKind::MutRef { .. }
            )
        })
    }

    /// Indexing a built-in sequence, also through a reference to one
    /// (`pick(&arr)[i]` where `pick` returns `&[T; N]`): the element is a
    /// place inside the sequence, not an independent owner.
    fn bc_is_builtin_index_projection(&self, object: &Expr) -> bool {
        self.bc_annotated_type(object).as_ref().is_some_and(|ty| {
            let mut ty = self.resolve_type_aliases(ty);
            while let TypeKind::Ref { inner } | TypeKind::MutRef { inner } = ty {
                ty = self.resolve_type_aliases(&inner.node);
            }
            matches!(
                ty,
                TypeKind::Array { .. }
                    | TypeKind::Slice { .. }
                    | TypeKind::FlexibleArray { .. }
                    | TypeKind::Bytes
            )
        })
    }

    /// `for value : array` over an owned prelude `Array[T]` whose elements own
    /// resources moves each element out (codegen `remove(0)`): the loop
    /// variable is an independent owner, not a view of the array.
    fn bc_moves_owned_array_elements(&self, iterable: &Expr) -> bool {
        let Some(TypeKind::Named { name, type_args }) = self
            .bc_annotated_type(iterable)
            .map(|ty| self.resolve_type_aliases(&ty))
        else {
            return false;
        };
        name == "Array"
            && type_args.len() == 1
            && self.bc_is_move_type(&self.resolve_type_aliases(&type_args[0].node))
    }

    /// A field may move out of a struct local whose destruction is structural
    /// (no source `free` hook) when the move runs unconditionally in the
    /// local's own control region: the code generator then destroys only the
    /// remaining fields. Branch- or loop-dependent moves stay rejected.
    /// `field` is the moved place's first-level field bit
    /// (`bc_root_field`): a loan of a different field does not block the
    /// move (D-037 per-field loans; plan C20j), since the local stays in
    /// place and only the moved field is given up.
    fn bc_can_move_field(&self, root: &str, field: Option<u64>, env: &MoveEnv) -> bool {
        let Some(var) = env.lookup(root) else {
            return false;
        };
        // Conditional moves are tracked by the runtime drop-guard mask. A
        // move inside a loop that does not declare the local must be undone
        // before the iteration ends (`bc_check_back_edge`), so every
        // iteration starts with the field owned.
        // Inside a closure only its own parameters (declared past the capture
        // boundary) are owned locals; captures belong to the environment.
        let captured = env
            .capture_boundary
            .is_some_and(|boundary| env.binding_depth(root).is_none_or(|depth| depth < boundary));
        let borrowed = |loan: &Option<Loan>| loan.as_ref().is_some_and(|loan| loan.overlaps(field));
        // A part of a value with a `free` hook (`Some(HJ { j, .. })`) stays
        // inside it: the hook's owner destroys it whole.
        let hook_part = env.hook_parts.contains_key(&var.binding);
        if var.moved_at.is_some() || borrowed(&var.shared_borrow) || borrowed(&var.exclusive_borrow) || captured || hook_part {
            return false;
        }
        // Generic structs qualify too: code generation compiles each concrete
        // specialization with its own structural cleanup plan.
        let Some(resolved) = var.ty.as_ref().map(|ty| self.resolve_type_aliases(ty)) else {
            return false;
        };
        let TypeKind::Named { name, .. } = &resolved else {
            return false;
        };
        // A by-value receiver of the type's own method may move fields out
        // even when the type has a `free` hook (D-028): the hook then does
        // not run and the remaining fields are destroyed one by one.
        let own_receiver = env.consuming_receiver.as_deref() == Some(root);
        self.struct_defs.contains_key(name)
            && (own_receiver || !self.consuming_receiver_methods.contains(&format!("{name}.free")))
            && !self.repr_c_structs.contains(name)
    }

    /// `mk().a`: an owned field of a struct temporary that moves out (plan
    /// C20i). Like code generation, only a one-word owned struct, enum or
    /// container field: a fixed array is a register block, and closures and
    /// trait objects keep their own ownership path.
    fn bc_moves_temporary_field(&self, expr: &Expr) -> bool {
        let ExprKind::Field { object, .. } = &expr.node else {
            return false;
        };
        self.bc_is_struct_temporary(object)
            && self.bc_receiver_is_move_type(expr)
            && self
                .bc_annotated_type(expr)
                .is_some_and(|ty| matches!(self.resolve_type_aliases(&ty), TypeKind::Named { .. }))
    }

    /// A struct value owned by the full expression rather than by a place,
    /// destructible field by field: a call, method call, `?` or struct
    /// literal result, or such a value's struct field (plan C20i).
    fn bc_is_struct_temporary(&self, object: &Expr) -> bool {
        let object = strip_groups(object);
        let Some(TypeKind::Named { name, .. }) =
            self.bc_annotated_type(object).map(|ty| self.resolve_type_aliases(&ty))
        else {
            return false;
        };
        if !self.struct_defs.contains_key(&name)
            || self.consuming_receiver_methods.contains(&format!("{name}.free"))
            || self.repr_c_structs.contains(&name)
        {
            return false;
        }
        match &object.node {
            ExprKind::Call { .. } | ExprKind::MethodCall { .. } | ExprKind::Try { .. } | ExprKind::StructInit { .. } => true,
            ExprKind::Field { object: parent, .. } => self.bc_is_struct_temporary(parent),
            _ => false,
        }
    }

    /// Every struct on the way to a nested field (`p.inner` in
    /// `p.inner.name`) must itself be destructible field by field.
    fn bc_field_chain_movable(&self, object: &Expr) -> bool {
        let ExprKind::Field { object: parent, .. } = &object.node else {
            return true;
        };
        let Some(TypeKind::Named { name, .. }) =
            self.bc_annotated_type(object).map(|ty| self.resolve_type_aliases(&ty))
        else {
            return false;
        };
        self.struct_defs.contains_key(&name)
            && !self.consuming_receiver_methods.contains(&format!("{name}.free"))
            && !self.repr_c_structs.contains(&name)
            && self.bc_field_chain_movable(parent)
    }

    /// A fixed array owned by the full expression rather than by a place:
    /// returned by value from a call (`mkt()`, `mkr()?`) or selected from
    /// such a temporary (`mkn()[i]`). Its selected element may move out;
    /// code generation destroys the other elements at the indexing (plan
    /// item 43). A call returning a reference to an array is not one.
    fn bc_is_fixed_array_temporary(&self, object: &Expr) -> bool {
        if !self
            .bc_annotated_type(object)
            .is_some_and(|ty| matches!(self.resolve_type_aliases(&ty), TypeKind::Array { .. }))
        {
            return false;
        }
        let mut temporary = object;
        while let ExprKind::Group(inner) = &temporary.node {
            temporary = inner;
        }
        match &temporary.node {
            // An array literal indexed in place (`[mk(1), mk(2)][i]`, audit
            // 2026-12-08: its elements leaked) is a temporary too.
            ExprKind::Call { .. } | ExprKind::MethodCall { .. } | ExprKind::Try { .. } | ExprKind::ArrayLit(_) => true,
            ExprKind::Index { .. } if self.bc_is_index_value(temporary) => true,
            ExprKind::Index { object, indices } => {
                indices.len() == 1 && self.bc_is_fixed_array_temporary(object)
            }
            _ => false,
        }
    }

    /// A move out of a place whose owner could not be destroyed afterwards
    /// (D-038 item 8: permanent rules, not missing features).
    fn bc_reject_partial_move(&mut self, expr: &Expr) {
        let message = match &strip_groups(expr).node {
            ExprKind::Unary { op: UnaryOpKind::Deref, .. } => {
                "cannot move a value out of a reference: the referent still owns it; use it through the reference or move the owner"
            }
            // A fixed array has no `remove` (C9, 2026-12-13: the hint named
            // one; whether constant-index moves become supported is В52).
            ExprKind::Index { object, .. }
                if self
                    .bc_annotated_type(object)
                    .is_some_and(|ty| matches!(self.resolve_type_aliases(&ty), TypeKind::Array { .. })) =>
            {
                "cannot move this element out of a fixed array: only an element of a local array with an integer literal index (`a[0]`) moves out, while that element is not borrowed (D-048); borrow it (`&a[i]`), copy its contents, or move the whole array"
            }
            ExprKind::Index { .. } => {
                "cannot move an element out of a collection by index: the remaining elements would lose their owner; borrow it (`&a[i]`, `get_ref`), take it out with `remove`, or move the whole collection"
            }
            _ => {
                "cannot move this field out: its owner has a `free` hook, is a C struct, or is reached through an index or reference, so it must stay whole; borrow the field or move the whole value"
            }
        };
        self.push_error(expr.span, "S10", message.to_string());
    }

    /// The first place-level move exception is deliberately confined to a
    /// terminal `return self.field` from a by-value inherent receiver.  The
    /// code generator independently requires a structural drop plan with an
    /// action for this exact field, and filters that action for this return
    /// only.  Keeping this predicate syntactic avoids accidentally admitting
    /// aliases, nested projections, casts, or ordinary call arguments.
    fn bc_can_return_receiver_field(&self, expr: &Expr, env: &MoveEnv) -> bool {
        let Some(receiver) = env.consuming_receiver.as_deref() else {
            return false;
        };
        let ExprKind::Field {
            object,
            name: field,
        } = &expr.node
        else {
            return false;
        };
        let ExprKind::Ident(object_name) = &object.node else {
            return false;
        };
        if object_name != receiver {
            return false;
        }
        let Some(TypeKind::Named { name, type_args }) = env
            .lookup(receiver)
            .and_then(|variable| variable.ty.as_ref())
            .map(|ty| self.resolve_type_aliases(ty))
        else {
            return false;
        };
        // A type with a `free` hook qualifies too (D-028): moving a field
        // out of its own receiver skips the hook.
        if !type_args.is_empty() || self.repr_c_structs.contains(&name) {
            return false;
        }
        let Some((_, field_ty)) = self
            .struct_defs
            .get(&name)
            .and_then(|fields| fields.iter().find(|(candidate, _)| candidate == field))
        else {
            return false;
        };
        let TypeKind::Named {
            name: field_name,
            type_args: field_type_args,
        } = self.resolve_type_aliases(field_ty)
        else {
            return false;
        };
        field_type_args.is_empty()
            && self.bc_structural_drop_action_for_named(&name, &mut HashSet::new())
            && (self
                .consuming_receiver_methods
                .contains(&format!("{field_name}.free"))
                || self.bc_structural_drop_action_for_named(&field_name, &mut HashSet::new()))
    }

    /// Mirrors the deliberately small structural-drop domain in codegen.  This
    /// makes the borrow-check exception conditional on an actual field action,
    /// rather than merely on a field having a named type.
    fn bc_structural_drop_action_for_named(
        &self,
        name: &str,
        visiting: &mut HashSet<String>,
    ) -> bool {
        if self.repr_c_structs.contains(name) || !visiting.insert(name.to_string()) {
            return false;
        }
        let Some(fields) = self.struct_defs.get(name) else {
            visiting.remove(name);
            return false;
        };
        let mut has_action = false;
        for (_, field_ty) in fields {
            let TypeKind::Named {
                name: field_name,
                type_args,
            } = self.resolve_type_aliases(field_ty)
            else {
                if matches!(
                    self.resolve_type_aliases(field_ty),
                    TypeKind::Fn { .. }
                        | TypeKind::Dyn { .. }
                        | TypeKind::Array { .. }
                        | TypeKind::Slice { .. }
                        | TypeKind::FlexibleArray { .. }
                ) {
                    visiting.remove(name);
                    return false;
                }
                continue;
            };
            if !type_args.is_empty() {
                visiting.remove(name);
                return false;
            }
            let drop_hook = format!("{field_name}.free");
            if self.consuming_receiver_methods.contains(&drop_hook) {
                has_action = true;
            } else if self.bc_structural_drop_action_for_named(&field_name, visiting) {
                has_action = true;
            } else {
                visiting.remove(name);
                return false;
            }
        }
        visiting.remove(name);
        has_action
    }

    /// Until a two-phase exclusive borrow of the field `place` starts, the
    /// storage that holds the field must stay: its address is taken before
    /// the later operands run, and `o.i.w.set(o.rebuild())` replaced `o.i`
    /// under it. A whole local (`a.push(a.pop())`) and an element of a local
    /// array keep their address in the frame.
    fn bc_reserve_exclusive_place(&self, place: &Expr, env: &mut MoveEnv) -> Option<ReservedPlace> {
        let place = strip_groups(place);
        let name = projection_root_ident(place)?;
        let mut projection = place;
        let through_field = loop {
            match &projection.node {
                ExprKind::Field { .. } => break true,
                ExprKind::Group(inner) | ExprKind::Index { object: inner, .. } => projection = inner,
                _ => break false,
            }
        };
        if !through_field {
            return None;
        }
        let field = self.bc_root_field(place, env);
        let depth = env.scopes.len().saturating_sub(1);
        let variable = env.lookup_mut(name)?;
        let previous = variable.pending_storage;
        match &mut variable.pending_storage {
            Some(loan) => loan.join_field(field),
            loan @ None => *loan = Some(Loan { field, ..Loan::whole(place.span, depth) }),
        }
        Some(ReservedPlace { root: name.to_string(), previous })
    }

    /// `two(&o.i.w!, o.rebuild())`: the address of `o.i.w` is taken first, so
    /// `argument` may not replace what holds it. A plain `&o.n!` replaces
    /// nothing.
    fn bc_reserve_earlier_arguments(&self, arguments: &[&Expr], argument: &Expr, env: &mut MoveEnv) -> Vec<ReservedPlace> {
        if matches!(strip_groups(argument).node, ExprKind::Unary { op: UnaryOpKind::RefMut, .. }) && !evaluates_a_call(argument) {
            return Vec::new();
        }
        (arguments.iter())
            .filter(|earlier| earlier.span.end <= argument.span.start)
            .filter_map(|earlier| match &strip_groups(earlier).node {
                ExprKind::Unary { op: UnaryOpKind::RefMut, expr: place } => self.bc_reserve_exclusive_place(place, env),
                _ => None,
            })
            .collect()
    }

    /// Whether code generation finds the receiver `object` of `call` after
    /// the arguments ran (`compile_late_receiver_call`): the method writes it,
    /// and it is a part of a variable reached without a call.
    fn bc_finds_receiver_after_arguments(&self, call: &Expr, object: &Expr) -> bool {
        !matches!(strip_groups(object).node, ExprKind::Ident(_))
            && !self.bc_is_dynamic_receiver(object)
            && self
                .latest_annotation(call.span)
                .and_then(|annotation| annotation.declared_fn())
                .is_some_and(|name| {
                    self.explicit_exclusive_receiver_methods.contains(name)
                        && self.resolve_symbol(name).is_some_and(|symbol| !symbol.variadic)
                })
            && self.bc_finds_place_after_value(object)
    }

    /// `two(&o.i.w!, rebuild(o))` with `o: &O!`: the callee may replace the
    /// storage an evaluated operand needs.
    fn bc_reject_reserved_capability(&mut self, argument: &Expr, env: &MoveEnv) {
        if self.bc_is_exclusive_capability(argument)
            && let Some(name) = projection_root_ident(argument)
            && let Some(loan) = env.lookup(name).and_then(|var| var.pending_storage)
            && loan.overlaps(self.bc_root_field(argument, env))
        {
            self.push_error(argument.span, "S10", format!(
                "cannot replace `{name}` while an evaluated operand needs its storage (observed at {})",
                self.loan_label(loan.at)));
        }
    }

    /// The activation of a two-phase exclusive receiver borrow, after the
    /// arguments: the receiver must still be available and not borrowed by
    /// anything that lives into the call.
    fn bc_activate_exclusive_receiver(&mut self, object: &Expr, env: &mut MoveEnv, at: Span) {
        // A field moved out leaves the fields beside it in place
        // (`z.q.take(1); z.r.bump(1)`).
        let receiver = self.bc_field_path(object).map(|(_, path)| path);
        let within = |inner: &str, outer: &str| inner == outer || inner.starts_with(&format!("{outer}."));
        if let Some(name) = projection_root_ident(object)
            && let Some(moved_at) = env.lookup(name).and_then(|var| {
                var.moved_at.or_else(|| {
                    var.moved_fields
                        .iter()
                        .find(|(moved, _)| {
                            receiver.as_ref().is_none_or(|path| within(path, moved) || within(moved, path))
                        })
                        .map(|(_, moved_at)| *moved_at)
                })
            })
        {
            self.push_error(
                object.span,
                "S10",
                format!(
                    "use of moved value '{name}' (moved at {})",
                    self.loan_label(moved_at)
                ),
            );
            return;
        }
        self.bc_reject_borrowed_write(object, env);
        self.bc_reject_writes_into_held_referents(object, env, at);
        self.bc_reject_writes_through_reference_fields(object, env, true);
        self.bc_mark_exclusive_receiver_loan(object, env, at);
    }

    /// A place reached through a reference-typed field (`c.buf` of
    /// `buf: &String!`) is written in that reference's referents: a live
    /// shared loan of a referent conflicts (audit 2026-12-08: a view
    /// `c.buf.as_str()` survived `c.buf.push_str(..)`). `outermost` also
    /// counts `place` itself (an exclusive method receiver auto-derefs it).
    fn bc_reject_writes_through_reference_fields(&mut self, place: &Expr, env: &MoveEnv, outermost: bool) {
        let Some(name) = projection_root_ident(place) else {
            return;
        };
        let target_span = place.span;
        let mut current = place;
        let mut first = true;
        loop {
            match &current.node {
                ExprKind::Group(inner) => current = inner,
                ExprKind::Unary { op: UnaryOpKind::Deref, expr: inner } => {
                    first = false;
                    current = inner;
                }
                ExprKind::Field { object, .. } | ExprKind::Index { object, .. } => {
                    let reference = matches!(current.node, ExprKind::Field { .. })
                        && (outermost || !first)
                        && self.bc_annotated_type(current).is_some_and(|ty| {
                            matches!(self.resolve_type_aliases(&ty), TypeKind::Ref { .. } | TypeKind::MutRef { .. })
                        });
                    if reference {
                        let mut referents = self.bc_view_origins(current, env);
                        referents.extend(self.bc_referent_view_origins(current, env));
                        for origin in referents {
                            if let Some(root) = origin.storage_root()
                                && root.name != name
                                && env.root(root).is_some_and(|var| var.shared_borrow.is_some())
                            {
                                self.push_error(
                                    target_span,
                                    "S10",
                                    format!(
                                        "cannot mutate through `{name}` while a string view or reference borrows owner `{}`",
                                        root.name
                                    ),
                                );
                            }
                        }
                    }
                    first = false;
                    current = object;
                }
                _ => break,
            }
        }
    }

    /// Exclusive access to a holder of an exclusive reference (`o.reset()`
    /// with `self: &Out!`, `reset(&o!)`, where `o.r: &In!`) may write into
    /// that reference's referent: a shared loan of the referent (a view
    /// `o.view()` still live) conflicts (audit 2026-12-08).
    fn bc_reject_writes_into_held_referents(&mut self, place: &Expr, env: &MoveEnv, at: Span) {
        let Some(name) = projection_root_ident(place) else {
            return;
        };
        let Some(holder) = env.lookup(name) else {
            return;
        };
        if holder.ty.as_ref().is_some_and(|ty| {
            matches!(self.resolve_type_aliases(ty), TypeKind::Ref { .. } | TypeKind::MutRef { .. } | TypeKind::RawPtr { .. })
        }) {
            // A reference variable's own write-through checks apply.
            return;
        }
        let held: Vec<OwnerRoot> = holder
            .view_origins
            .iter()
            .filter_map(|origin| origin.storage_root().cloned())
            .filter(|root| root.name != name)
            .collect();
        for root in held {
            if env
                .root(&root)
                .is_some_and(|var| var.exclusive_borrow.is_some() && var.shared_borrow.is_some())
            {
                self.push_error(
                    at,
                    "S10",
                    format!(
                        "cannot exclusively use `{name}` while a string view or reference borrows `{}`, which `{name}` may write through",
                        root.name
                    ),
                );
            }
        }
    }

    fn bc_mark_exclusive_receiver_loan(&mut self, object: &Expr, env: &mut MoveEnv, at: Span) {
        if let Some(name) = assignment_root_ident(object) {
            env.mark_exclusive_borrowed_field(name, at, self.bc_root_field(object, env));
        }
    }

    fn bc_reject_borrowed_write(&mut self, target: &Expr, env: &MoveEnv) {
        self.bc_reject_borrowed_write_through(target, env, true);
    }

    /// `through`: the write may go through a reference variable `target`
    /// names. An assignment `a = ...` to a reference variable rebinds it
    /// instead (plan item 37); its old referents are released by the
    /// assignment.
    fn bc_reject_borrowed_write_through(&mut self, target: &Expr, env: &MoveEnv, through: bool) {
        let Some(name) = projection_root_ident(target) else {
            return;
        };
        // Writing a field of an aggregate that merely holds views or shared
        // references (D-037) replaces those borrows; it does not write into
        // their owners. Only a write through a reference variable does.
        let holds_views_by_value = env.lookup(name).is_some_and(|variable| {
            variable.ty.as_ref().is_some_and(|ty| {
                !matches!(
                    self.resolve_type_aliases(ty),
                    TypeKind::Ref { .. } | TypeKind::MutRef { .. } | TypeKind::RawPtr { .. }
                )
            })
        });
        if !holds_views_by_value && through {
            let written = self.bc_owned_field_written(target, name, env);
            // `*pp = &y` with `pp = &r!` rebinds `r` (plan C20ap): what `r`
            // referred to is not written. Only when that rebinding applies
            // (`bc_local_reference_slot`); otherwise the new referent is not
            // recorded in the slot and the write stays conservative (review
            // of C20ap: a parameter stored through a merged `pp`).
            let slot_write = self.bc_local_reference_slot(target, env).is_some();
            self.bc_reject_write_into_borrowed_referents(name, target.span, written, slot_write, env);
        }
        // A write through a reference stored in a field (`*c.buf = ..` with
        // `buf: &String!`) writes into that reference's referents; assigning
        // the field itself (`c.buf = &t!`) only replaces it.
        if through {
            self.bc_reject_writes_through_reference_fields(target, env, false);
        }
        let replaces_storage = assignment_target_ident(target).is_some()
            || self.bc_annotated_type(target).is_some_and(|ty| {
                crate::runtime_layout::runtime_move_kind(&self.resolve_type_aliases(&ty))
                    == crate::runtime_layout::MoveKind::Owned
            });
        if replaces_storage
            && let Some(loan) = env.lookup(name).and_then(|var| var.pending_storage)
            && loan.overlaps(self.bc_root_field(target, env))
        {
            self.push_error(target.span, "S10", format!(
                "cannot replace `{name}` while an evaluated operand needs its storage (observed at {})",
                self.loan_label(loan.at)));
        }
        self.bc_reject_loaned_write(target, name, env);
    }

    /// A write through the reference variable `name` reaches its referents:
    /// a live string view or shared reference of one of them conflicts.
    /// An existing `&T!` capability (`r`, `h.r`) passed for an exclusive
    /// parameter: the callee may write through it, so a view taken through
    /// it (`const v = r.as_str(); grow(r)`) conflicts. Such a view borrows
    /// the referent, not `r` (plan C20t).
    /// A holder of an exclusive reference moved into a callee (`grow(h)`
    /// with `H { r: &String! }`) hands over that capability too: a live view
    /// taken through it (`h.r.as_str()`) conflicts, as for `&h!` (plan
    /// C20cz: the callee grew `t` under the view).
    fn bc_reject_moved_holder_capability(&mut self, argument: &Expr, env: &MoveEnv) {
        // Through an aggregate built in place (`grow(W { h: h })`,
        // `grow([h])`) or a branch value, the holder moves as well.
        match &strip_groups(argument).node {
            ExprKind::StructInit { fields, .. } => {
                for (_, field) in fields {
                    self.bc_reject_moved_holder_capability(field, env);
                }
                return;
            }
            ExprKind::ArrayLit(elements) => {
                for element in elements {
                    self.bc_reject_moved_holder_capability(element, env);
                }
                return;
            }
            ExprKind::Match { arms, .. } => {
                for arm in arms {
                    self.bc_reject_moved_holder_capability(&arm.expr, env);
                }
                return;
            }
            _ => {}
        }
        // `grow(w.h)`, `w.h.grow()`, `grow(w[0])`: a holder moved out of a
        // field or a fixed-array element (plans C20da, C20dd).
        if matches!(&strip_groups(argument).node, ExprKind::Ident(_) | ExprKind::Field { .. } | ExprKind::Index { .. })
            && projection_root_ident(argument).is_some()
            && self.bc_annotated_type(argument).is_some_and(|ty| {
                !matches!(self.resolve_type_aliases(&ty), TypeKind::Ref { .. } | TypeKind::MutRef { .. })
                    && self.bc_reaches_exclusive_reference(&ty)
            })
        {
            self.bc_reject_writes_into_held_referents(argument, env, argument.span);
        }
    }

    fn bc_reject_exclusive_capability_write(&mut self, argument: &Expr, env: &MoveEnv) {
        self.bc_reject_moved_holder_capability(argument, env);
        self.bc_reject_reserved_capability(argument, env);
        if !self.bc_is_exclusive_capability(argument)
            || !self
                .bc_annotated_type(argument)
                .is_some_and(|ty| matches!(self.resolve_type_aliases(&ty), TypeKind::MutRef { .. }))
        {
            return;
        }
        if let ExprKind::Ident(name) = &projection_base(argument).node {
            let name = name.clone();
            let written = self.bc_owned_field_written(argument, &name, env);
            self.bc_reject_write_into_borrowed_referents(&name, argument.span, written, false, env);
        }
    }

    /// Check that an exclusive reference `name` does not mutate any owner it
    /// exclusively borrows while a shared view/reference borrows that owner
    /// (ignoring owners only shared-viewed through `name`'s referent, such as
    /// `src: str` inside `Words`).
    fn bc_check_exclusive_referents(&mut self, name: &str, at: Span, env: &MoveEnv) {
        let Some(variable) = env.lookup(name) else {
            return;
        };
        let origins: Vec<ViewOrigin> = variable.view_origins.iter().cloned().collect();
        for origin in &origins {
            if let Some(root) = origin.storage_root()
                && env.root(root).is_some_and(|var| {
                    var.exclusive_borrow.is_some_and(|exclusive| {
                        var.shared_borrow.is_some_and(|shared| {
                            exclusive.field.is_none() || shared.overlaps(exclusive.field)
                        })
                    })
                })
            {
                self.push_error(
                    at,
                    "S10",
                    format!(
                        "cannot mutate through `{name}` while a string view or reference borrows owner `{}`",
                        root.name
                    ),
                );
            }
        }
    }

    /// Check that advancing a mutating iterator on the loop's back edge does
    /// not write into any storage still shared-borrowed by an outer binding or
    /// container from an earlier iteration.
    fn bc_check_iterator_back_edge_advance(
        &mut self,
        iterable: &Expr,
        outer: &MoveEnv,
        loop_env: &MoveEnv,
    ) {
        if let ExprKind::Unary {
            op: UnaryOpKind::RefMut,
            expr: place,
        } = &strip_groups(iterable).node
        {
            if let Some(name) = projection_root_ident(place) {
                if loop_env.lookup(name).and_then(|v| v.ty.as_ref()).is_some_and(|ty| {
                    matches!(
                        self.resolve_type_aliases(ty),
                        TypeKind::Ref { .. } | TypeKind::MutRef { .. }
                    )
                }) {
                    self.bc_check_exclusive_referents(name, iterable.span, loop_env);
                }
                self.bc_reject_writes_into_held_referents(place, loop_env, iterable.span);
                self.bc_reject_writes_through_reference_fields(place, loop_env, false);
                let written = self.bc_root_field(place, loop_env);
                if let Some(borrowed_at) = loop_env
                    .lookup(name)
                    .and_then(|variable| variable.shared_borrow)
                    .filter(|loan| loan.overlaps(written))
                    .map(|loan| loan.at)
                {
                    self.push_error(
                        iterable.span,
                        "S10",
                        format!(
                            "cannot mutate `{name}` while it is shared-borrowed (borrowed at {})",
                            self.loan_label(borrowed_at)
                        ),
                    );
                }
            }
            return;
        }
        if self.bc_is_exclusive_capability(iterable)
            && let ExprKind::Ident(name) = &projection_base(iterable).node
        {
            self.bc_check_exclusive_referents(name, iterable.span, loop_env);
            self.bc_reject_writes_through_reference_fields(iterable, loop_env, true);
            return;
        }
        let mut mutated_roots = self.bc_exclusive_roots(&[iterable], loop_env);
        for origin in self.bc_view_origins(iterable, outer) {
            if let ViewOrigin::Owner(root) = origin
                && outer
                    .root(&root)
                    .is_some_and(|var| var.exclusive_borrow.is_some())
            {
                mutated_roots.insert(root);
            }
        }
        for root in mutated_roots {
            if loop_env
                .root(&root)
                .and_then(|v| v.ty.as_ref())
                .is_some_and(|ty| {
                    matches!(
                        self.resolve_type_aliases(ty),
                        TypeKind::Ref { .. } | TypeKind::MutRef { .. }
                    )
                })
            {
                self.bc_check_exclusive_referents(&root.name, iterable.span, loop_env);
            }
            if let Some(borrowed_at) = loop_env
                .root(&root)
                .and_then(|variable| variable.shared_borrow)
                .filter(|loan| loan.overlaps(root.field))
                .map(|loan| loan.at)
            {
                self.push_error(
                    iterable.span,
                    "S10",
                    format!(
                        "cannot mutate `{}` while it is shared-borrowed (borrowed at {})",
                        root.name,
                        self.loan_label(borrowed_at)
                    ),
                );
            }
        }
    }

    /// The field of the reference `name`'s referent a write of `target`
    /// touches, when that field owns what it reaches (plan C20dj): a write
    /// through a reference field (`p.s.push_str(..)` with `s: &String!`)
    /// lands in storage other fields' views may name, so it is `None`.
    fn bc_owned_field_written(&self, target: &Expr, name: &str, env: &MoveEnv) -> Option<u64> {
        if projection_root_ident(target) != Some(name) {
            return None;
        }
        let (_, field_ty) = self.bc_reference_owning_field(target, env)?;
        if self.bc_reaches_exclusive_reference(&field_ty) {
            return None;
        }
        self.bc_root_field(target, env)
    }

    fn bc_reject_write_into_borrowed_referents(
        &mut self,
        name: &str,
        at: Span,
        written: Option<u64>,
        slot_write: bool,
        env: &MoveEnv,
    ) {
        let Some(variable) = env.lookup(name) else {
            return;
        };
        let reference_binding = variable.binding;
        for origin in &variable.view_origins {
            // A reference slot (`*pp` of type `&T`) lies only in storage
            // that can hold a reference: an owner holding no views (`x:
            // String`, reached through the slot's old value) is not written.
            if slot_write
                && let Some(root) = origin.storage_root()
                && env
                    .root(root)
                    .and_then(|var| var.ty.as_ref())
                    .is_some_and(|ty| !self.bc_may_hold_borrowed_views(ty))
            {
                continue;
            }
            // What `name`'s referent holds through another shared reference
            // parameter (`self.values.push(value)` with `value: &V`) is no
            // storage `name` writes: a shared referent is never written, and
            // `name` cannot alias it (plan C20bx: `HashMap[K, &V].insert`).
            if let ViewOrigin::Parameter { reference_root: Some(root), .. } = origin
                && root.name != name
                && env.root(root).and_then(|var| var.ty.as_ref()).is_some_and(|ty| {
                    matches!(self.resolve_type_aliases(ty), TypeKind::Ref { .. })
                })
            {
                continue;
            }
            // An exclusive reference into one field (`&p.a!`) writes only
            // that field: a shared loan of another field (`&p.b`) is
            // unaffected (field-level loans).
            // A write of one field through the reference `name` itself
            // (`b.lens.push(..)` with `b: &B!`) leaves a loan of another
            // field of `b` alone (plan C20dj).
            let written = if root_is(origin, reference_binding) { written } else { None };
            if let Some(root) = origin.storage_root()
                && env.root(root).is_some_and(|var| {
                    var.shared_borrow.is_some_and(|shared| {
                        shared.overlaps(written)
                            && var
                                .exclusive_borrow
                                .is_none_or(|exclusive| exclusive.field.is_none() || shared.overlaps(exclusive.field))
                    })
                })
            {
                self.push_error(
                    at,
                    "S10",
                    format!(
                        "cannot mutate through `{name}` while a string view or reference borrows owner `{}`",
                        root.name
                    ),
                );
            }
        }
    }

    /// A write of `target` (rooted at `name`) while a live shared or
    /// exclusive loan of the written part exists.
    fn bc_reject_loaned_write(&mut self, target: &Expr, name: &str, env: &MoveEnv) {
        // Writing `p.b` does not touch a loan of `p.a` (field-level loans).
        let written = self.bc_root_field(target, env);
        if let Some(borrowed_at) = env
            .lookup(name)
            .and_then(|variable| variable.shared_borrow)
            .filter(|loan| loan.overlaps(written))
            .map(|loan| loan.at)
        {
            self.push_error(
                target.span,
                "S10",
                format!(
                    "cannot mutate `{name}` while it is shared-borrowed (borrowed at {})",
                    self.loan_label(borrowed_at)
                ),
            );
        }
        if let Some(borrowed_at) = env
            .lookup(name)
            .and_then(|variable| variable.exclusive_borrow)
            .filter(|loan| loan.overlaps(written))
            .map(|loan| loan.at)
        {
            self.push_error(
                target.span,
                "S10",
                format!(
                    "cannot mutate `{name}` while it is exclusively borrowed (borrowed at {})",
                    self.loan_label(borrowed_at)
                ),
            );
        }
    }
}

fn assignment_root_ident(expr: &Expr) -> Option<&str> {
    match &expr.node {
        ExprKind::Ident(name) => Some(name),
        ExprKind::Group(inner) => assignment_root_ident(inner),
        ExprKind::Field { object, .. } | ExprKind::Index { object, .. } => {
            assignment_root_ident(object)
        }
        _ => None,
    }
}

#[cfg(test)]
mod string_view_tests {
    use super::*;
    use crate::{lexer::Lexer, parser::Parser};

    const OWNERS: &str = r#"
struct Owner { text: str }
impl Owner {
    fn view(self: &Owner) str { ret self.text; }
    fn edit(self: &Owner!) void { self.text = "changed"; }
    fn free(self: Owner) void {}
}
fn make() Owner { ret Owner { text: "held" }; }
fn sink(text: str) void {}
fn forward(text: str) str { ret text; }
fn borrowed(owner: &Owner) str { ret owner.view(); }
"#;

    fn analyze(body: &str) -> SemanticReport {
        let source = format!("{OWNERS}\n{body}");
        let program = Parser::new(Lexer::new(&source).tokenize()).parse().unwrap();
        Analyzer::new().analyze_program(&program)
    }

    fn rejects_view(body: &str) {
        let report = analyze(body);
        assert!(
            report.errors.iter().any(|error| error.code == "S10"
                && (error.message.contains("string view")
                    || error.message.contains("shared-borrow"))),
            "missing ownership diagnostic for {body}: {:?}",
            report.errors
        );
    }

    #[test]
    fn pending_operands_keep_owner_storage_live() {
        for body in [
            "fn main() void { var owner=make(); var equal=owner.view()==(owner=make()).view(); }",
            "fn main() void { var owner=make(); var text=owner.view()+(owner=make()).view(); }",
            "fn main() i32 { var owner=make(); ret owner.view()[(owner=make()).view().len()-1]; }",
            "fn one(x:i32)i32{ret 1;} fn two(x:i32)i32{ret 2;} fn main()i32{var f:fn(i32)i32=one;ret f((f=two)(0));}",
            "enum E{Value(i32),Other,} fn main()i32{var e:E=E.Value(1);ret match e{Value(x) if((e=E.Value(2))==E.Other):x,Value(y):y,_:0,};}",
        ] {
            let report = analyze(body);
            assert!(
                report.errors.iter().any(|error| error.code == "S10"
                    && (error.message.contains("shared-borrow")
                        || error.message.contains("evaluated operand"))),
                "{body}: {:?}",
                report.errors
            );
        }
    }

    #[test]
    fn assignment_places_are_found_after_the_value() {
        for (body, message) in [
            ("fn main() void { var owner=make(); owner.text=(owner=make()).text; }", "inside `owner` itself"),
            ("fn eat(o:Owner)str{ret \"new\";} fn main() void { var owner=make(); owner.text=eat(owner); }", "the assigned value moved it"),
            ("struct Number{value:i32,} fn main()void{var a=Number{value:1};var b=Number{value:2};var r=&a!;r.value=(r=&b!).value;}", "cannot rebind a reference"),
        ] {
            let report = analyze(body);
            assert!(
                report.errors.iter().any(|error| error.code == "S10" && error.message.contains(message)),
                "{body}: {:?}",
                report.errors
            );
        }
        let replaced = "struct Number{value:i32,} fn main()i32{var n=Number{value:1};n.value=(n=Number{value:2}).value+1;ret n.value;}";
        let report = analyze(replaced);
        assert!(report.errors.is_empty(), "{replaced}: {:?}", report.errors);
    }

    #[test]
    fn pending_observation_loans_end_with_the_operation() {
        for body in [
            "fn main()void{var owner=make();var equal=owner.view()==owner.view();owner=make();}",
            "fn main()void{var owner=make();owner.text=\"new\";owner=make();}",
            "fn main()i32{var a=[1,2];a[0]=(a[1]=3);ret a[0];}",
            "struct Number{value:i32,} fn main()i32{var n=Number{value:1};n.value+=(n.value=2);ret n.value;}",
            "struct Number{value:i32,} fn main()i32{var n=Number{value:1};n.value=(n.value=2)+1;ret n.value;}",
            "struct Number{value:i32,} fn main()i32{var n=Number{value:1};ret n.value+(n=Number{value:2}).value;}",
            "fn one(x:i32)i32{ret x;} fn two(x:i32)i32{ret x;} fn main()i32{var f:fn(i32)i32=one;var n=f(0);f=two;ret f(n);}",
        ] {
            let report = analyze(body);
            assert!(report.errors.is_empty(), "{body}: {:?}", report.errors);
        }
    }

    #[test]
    fn pending_receiver_storage_allows_scalar_writes_and_consuming_reownership() {
        let rejected = analyze(
            "impl Owner{fn read(receiver:Owner, ignored:usize)usize{ret receiver.text.len();}} fn main()void{var owner=make();owner.read((owner=make()).text.len());}",
        );
        assert!(
            rejected
                .errors
                .iter()
                .any(|error| error.code == "S10" && error.message.contains("evaluated operand")),
            "{:?}",
            rejected.errors
        );
        for body in [
            "struct Number{value:i32,} impl Number{fn read(receiver:Number, ignored:i32)i32{ret receiver.value;}} fn main()i32{var n=Number{value:1};ret n.read((n.value=2));}",
            "impl Owner{fn consume(self:Owner, ignored:usize)usize{ret self.text.len();}} fn main()void{var owner=make();owner.consume((owner=make()).text.len());owner.free();}",
        ] {
            let report = analyze(body);
            assert!(report.errors.is_empty(), "{body}: {:?}", report.errors);
        }
    }

    #[test]
    fn ownership_checks_follow_written_arguments_and_fields() {
        // Call arguments, named ones included, and the fields of a struct
        // literal run in written order (D-049).
        for body in [
            "fn take(first:usize,second:Owner)void{second.free();} fn main()void{var owner=make();take(second=owner,first=(owner=make()).text.len());owner.free();}",
            "struct Pair{first:usize,second:Owner,} fn main()void{var owner=make();var pair=Pair{second:owner,first:(owner=make()).text.len()};owner.free();}",
            "struct Reader{value:i32,} impl Reader{fn take(self:&Reader,first:usize,second:Owner)void{second.free();}} fn main()void{var reader=Reader{value:1};var owner=make();reader.take(second=owner,first=(owner=make()).text.len());owner.free();}",
        ] {
            let report = analyze(body);
            assert!(report.errors.is_empty(), "{body}: {:?}", report.errors);
        }
        for body in [
            "fn take(first:Owner,second:usize)void{first.free();} fn main()void{var owner=make();take(second=(owner=make()).text.len(),first=owner);owner.free();}",
            "struct Pair{first:Owner,second:usize,} fn main()void{var owner=make();var pair=Pair{second:(owner=make()).text.len(),first:owner};owner.free();}",
            "struct Reader{value:i32,} impl Reader{fn take(self:&Reader,first:Owner,second:usize)void{first.free();}} fn main()void{var reader=Reader{value:1};var owner=make();reader.take(second=(owner=make()).text.len(),first=owner);owner.free();}",
        ] {
            let report = analyze(body);
            assert!(
                report
                    .errors
                    .iter()
                    .any(|error| error.code == "S10" && error.message.contains("moved")),
                "{body}: {:?}",
                report.errors
            );
        }
    }

    #[test]
    fn consumed_assignment_results_move_the_new_destination_owner() {
        for body in [
            "fn take(value:Owner)void{value.free();} fn main()void{var owner=make();take((owner=make()));owner.free();}",
            "struct Pair{first:Owner,second:Owner,} fn main()void{var owner=make();var pair=Pair{first:owner,second:(owner=make())};owner.free();}",
        ] {
            let report = analyze(body);
            assert!(
                report
                    .errors
                    .iter()
                    .any(|error| error.code == "S10" && error.message.contains("moved")),
                "{body}: {:?}",
                report.errors
            );
        }
        let report = analyze(
            "fn take(value:Owner)void{value.free();} fn main()void{var owner=make();take((owner=make()));owner=make();owner.free();}",
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        let report = analyze(
            "fn take(value:Owner)void{value.free();} fn main()void{var owner=make();var i:i32=0;for(i<2){take((owner=make()));i+=1;}}",
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        let report = analyze(
            "struct Holder{inner:Owner,} fn take(value:Owner)void{value.free();} fn main()void{var holder=Holder{inner:make()};take((holder.inner=make()));}",
        );
        assert!(
            report
                .errors
                .iter()
                .any(|error| error.code == "S10" && error.message.contains("cannot move this field out")),
            "{:?}",
            report.errors
        );
    }

    #[test]
    fn closed_function_value_calls_end_their_reference_loans() {
        // D-037 item 4: a call through a `fn` value whose closed targets
        // (here only `observe`) retain and store nothing ends its temporary
        // loan like a direct call; pending storage regions do not extend it.
        for body in [
            "fn observe(value:&Owner)i32{ret 0;} fn main()void{var owner=make();var f:fn(&Owner)i32=observe;f(&owner);owner.free();}",
            "fn observe(value:&Owner)i32{ret 0;} fn main()void{var owner=make();var f:fn(&Owner)i32=observe;var n=1+f(&owner);owner.free();}",
        ] {
            let report = analyze(body);
            assert!(report.errors.is_empty(), "{body}: {:?}", report.errors);
        }
    }

    #[test]
    fn match_bindings_cannot_hide_borrowed_view_origins() {
        for body in [
            "enum Wrap { Item(Owner) } fn leak(w: Wrap) str { ret match w { Wrap.Item(owner): owner.view(), }; }",
            "enum Wrap { Item(Owner) } struct Holder { text: str } fn stash(w: Wrap) Holder { ret Holder { text: match w { Wrap.Item(owner): owner.view(), } }; }",
            "enum Wrap { Item(Owner) } fn main() void { const wrapped: Wrap = Wrap.Item(make()); const text = match wrapped { Wrap.Item(owner): owner.view(), }; sink(text); }",
        ] {
            rejects_view(body);
        }
    }

    #[test]
    fn owned_match_payloads_transfer_storage_and_keep_external_roots() {
        let report = analyze(
            "enum Wrap { Item(Owner) } fn take(value: Wrap) Owner { ret match value { Wrap.Item(owner): owner, }; } fn main() void { var owner = take(Wrap.Item(make())); sink(owner.view()); }",
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        rejects_view(
            "struct View { text: str } fn wrap(text: str) View { ret View { text: text }; } enum Wrap { Item(View) } fn make_wrap(text: str) Wrap { ret Wrap.Item(wrap(text)); } fn main() void { var owner = make(); var value = make_wrap(owner.view()); owner.free(); match value { Wrap.Item(view): sink(view.text), }; }",
        );
    }

    #[test]
    fn branch_moves_update_the_declaration_instead_of_its_shadow() {
        rejects_view(
            "fn main() void { var owner = make(); var view = owner.view(); if (true) { var owner = make(); owner.free(); } owner.free(); sink(view); }",
        );
        let report = analyze(
            "fn main() void { var owner = make(); if (true) { var owner = make(); owner.free(); } sink(owner.view()); }",
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);
    }

    #[test]
    fn moved_exclusive_parameter_rebases_the_capability_root() {
        let report = analyze(
            "fn inspect(owner: &Owner!) void { const alias = owner; const text = alias.view(); sink(text); }",
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        rejects_view(
            "fn inspect(owner: &Owner!) void { const alias = owner; const text = alias.view(); alias.edit(); sink(text); }",
        );
        for body in [
            "fn inspect(owner: &Owner!) void { const alias = owner; if (true) { const alias = alias; const text = alias.view(); sink(text); } }",
            "fn inspect(owner: &Owner!) void { const alias = owner; const second = alias; const text = second.view(); sink(text); }",
        ] {
            let report = analyze(body);
            assert!(report.errors.is_empty(), "{body}: {:?}", report.errors);
        }
    }

    #[test]
    fn a_root_does_not_resolve_a_reused_scope_declaration() {
        let mut env = MoveEnv::new();
        env.enter_scope();
        let first_span = Span::new(1, 1, 0, 5);
        env.declare("owner".into(), Some(TypeKind::Str), first_span, 0);
        let first = env.owner_root("owner").unwrap();
        let mut old_branch = env.clone();
        old_branch.mark_moved("owner", first_span);
        env.exit_scope();
        env.enter_scope();
        env.declare(
            "owner".into(),
            Some(TypeKind::Str),
            Span::new(2, 1, 6, 11),
            0,
        );
        assert!(env.root(&first).is_none());
        assert_ne!(env.owner_root("owner").unwrap(), first);
        env.apply_branch_moves(&old_branch);
        assert!(env.lookup("owner").unwrap().moved_at.is_none());
    }

    #[test]
    fn views_derived_from_exclusive_parameters_freeze_mutation_until_scope_exit() {
        rejects_view(
            "fn edit(owner: &Owner!) void { const text = owner.view(); owner.edit(); sink(text); }",
        );
        let report = analyze(
            "fn edit(owner: &Owner!) void { if (true) { const text = owner.view(); sink(text); } owner.edit(); }",
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);
    }

    #[test]
    fn temporary_views_cannot_be_bound_returned_or_forwarded_into_storage() {
        for body in [
            "fn main() void { var view = make().view(); }",
            "fn leak() str { ret make().view(); } fn main() void {}",
            "fn main() void { const view: str = forward(make().view()); }",
            "fn main() void { var view: str = \"\"; view = make().view(); }",
        ] {
            rejects_view(body);
        }
    }

    #[test]
    fn full_expression_temporary_views_remain_usable() {
        let report = analyze(
            "fn main() void { sink(make().view()); sink(forward(make().view())); var length = make().view().len(); }",
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);
    }

    #[test]
    fn local_views_freeze_owner_moves_and_mutation() {
        for action in [
            "owner.free();",
            "owner.edit();",
            "owner.text = \"changed\";",
        ] {
            rejects_view(&format!(
                "fn main() void {{ var owner = make(); var view = owner.view(); {action} sink(view); }}"
            ));
        }
        rejects_view(
            "type Alias = Owner; fn main() void { var owner: Alias = make(); var view = owner.view(); owner.free(); sink(view); }",
        );
    }

    #[test]
    fn view_aliases_and_reference_aliases_retain_the_owner_root() {
        rejects_view(
            "fn main() void { var owner = make(); var view = owner.view(); var alias: str = (view as str); owner.free(); sink(alias); }",
        );
        rejects_view(
            "fn leak() str { var owner = make(); var reference = &owner; ret reference.view(); } fn main() void {}",
        );
        rejects_view(
            "fn main() void { var owner = make(); var reference = &owner!; var view = reference.view(); reference.edit(); sink(view); }",
        );
    }

    #[test]
    fn reference_mutation_without_a_derived_view_is_legal() {
        let report = analyze(
            "fn main() void { var owner = make(); var reference = &owner!; reference.edit(); }",
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);
    }

    #[test]
    fn by_value_parameters_and_owned_local_fields_cannot_return_views() {
        rejects_view("fn leak(owner: Owner) str { ret owner.view(); } fn main() void {}");
        rejects_view("fn leak() str { var owner = make(); ret owner.text; } fn main() void {}");
    }

    #[test]
    fn borrowed_inputs_remain_external_and_caller_roots_are_propagated() {
        let report = analyze("fn main() void { sink(borrowed(&make())); }");
        // Existing address-of checking independently rejects references to
        // temporaries; direct method borrowing is the supported expression form.
        assert!(!report.errors.is_empty());
        rejects_view(
            "fn main() void { var owner = make(); var view = borrowed(&owner); owner.free(); sink(view); }",
        );
        rejects_view(
            "fn main() void { var owner = make(); var view = owner.view(); var alias = forward(&view); owner.free(); sink(alias); }",
        );
        let report = analyze(
            "fn passthrough(text: str) str { ret forward(text); } fn main() void { sink(passthrough(\"literal\")); }",
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);
    }

    #[test]
    fn a_view_cannot_outlive_an_inner_owner_when_assigned_outward() {
        rejects_view(
            "fn main() void { var view: str = \"\"; if (true) { var owner = make(); view = owner.view(); } sink(view); }",
        );
    }

    #[test]
    fn inner_view_scope_releases_its_shared_loan() {
        let report = analyze(
            "fn main() void { var owner = make(); if (true) { var view = owner.view(); sink(view); } owner.free(); }",
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);
    }

    #[test]
    fn owner_rooted_views_cannot_escape_into_aggregates_arrays_or_closures() {
        // D-037: a local aggregate may hold a local owner's view; the owner
        // stays borrowed while the aggregate is used.
        for body in [
            "struct Holder { text: str } fn main() void { var owner = make(); var holder = Holder { text: owner.view() }; }",
            "fn main() void { var owner = make(); var value = Some(owner.view()); }",
        ] {
            let report = analyze(body);
            assert!(report.errors.is_empty(), "{body}: {:?}", report.errors);
        }
        for body in [
            "struct Holder { text: str } fn main() void { var owner = make(); var holder = Holder { text: owner.view() }; owner.free(); var t = holder.text; }",
            // D-038 item 3: an array literal holds views like a struct.
            "fn main() void { var owner = make(); var array = [owner.view()]; owner.free(); sink(array[0]); }",
            "fn main() void { var owner = make(); var view = owner.view(); const closure: fn() str = || view; owner.edit(); const again = closure(); }",
            "fn main() void { var closure: fn() str = || make().view(); }",
            "struct Holder { text: str } fn main() void { var holder = Holder { text: \"\" }; holder.text = make().view(); }",
        ] {
            rejects_view(body);
        }
    }

    #[test]
    fn direct_call_arguments_hold_views_until_sibling_arguments_finish() {
        rejects_view(
            "fn release(owner: Owner) i32 { owner.free(); ret 0; } fn pair(text: str, ignored: i32) void {} fn main() void { var owner = make(); pair(owner.view(), release(owner)); }",
        );
    }

    #[test]
    fn shadowed_bindings_preserve_the_original_owner_identity() {
        rejects_view(
            "fn leak() str { var owner = make(); if (true) { var owner = owner.view(); ret owner; } ret \"\"; } fn main() void {}",
        );
    }

    #[test]
    fn aggregate_helper_results_retain_owner_roots() {
        for body in [
            "struct View { text: str } fn wrap(text: str) View { ret View { text: text }; } fn main() void { var owner = make(); var view = wrap(owner.view()); owner.free(); sink(view.text); }",
            "struct View { text: str } fn wrap(text: str) View { ret View { text: text }; } fn leak() View { var owner = make(); ret wrap(owner.view()); }",
            "struct View { text: str } fn wrap(text: str) View { ret View { text: text }; } enum Wrap { Item(View) } fn leak() Wrap { var owner = make(); ret Wrap.Item(wrap(owner.view())); }",
            "struct View { text: str } fn wrap(text: str) View { ret View { text: text }; } fn main() void { var outer = wrap(\"static\"); if (true) { var owner = make(); outer = wrap(owner.view()); } sink(outer.text); }",
        ] {
            rejects_view(body);
        }
    }

    #[test]
    fn unavailable_aggregate_results_do_not_prove_static_lifetimes() {
        for declaration in [
            "struct View { text: str } fn opaque() View; fn main() void { var view = opaque(); sink(view.text); }",
            "struct View { text: str } fn opaque(text: str) View; fn main() void { var view = opaque(\"literal\"); sink(view.text); }",
        ] {
            rejects_view(declaration);
        }
    }

    #[test]
    fn aggregate_result_composition_preserves_static_and_unused_arguments() {
        for body in [
            "struct View { text: str } fn wrap(a: str, ignored: str) View { ret View { text: a }; } fn main() void { var first = make(); var second = make(); var view = wrap(first.view(), second.view()); second.free(); sink(view.text); }",
            "struct View { text: str } fn wrap(a: str) View { ret View { text: \"static\" }; } fn main() void { var owner = make(); var view = wrap(owner.view()); owner.free(); sink(view.text); }",
            "struct View { text: str } fn wrap(a: str) View { ret View { text: a }; } fn main() void { var owner = make(); if (true) { var view = wrap(owner.view()); sink(view.text); } owner.free(); }",
        ] {
            let report = analyze(body);
            assert!(report.errors.is_empty(), "{body}: {:?}", report.errors);
        }
    }

    #[test]
    fn destructor_field_arguments_do_not_freeze_the_receiver_after_the_call() {
        let report = analyze(
            r#"
@intrinsic("quazi.free") unsafe fn release_data(data: str) void;
struct Buffer { data: str }
impl Buffer { fn free(self: Buffer) void { unsafe { release_data(self.data); } self.data = ""; } }
fn main() void {}
"#,
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);
    }

    #[test]
    fn raw_allocated_views_can_still_construct_a_new_owned_result() {
        let report = analyze(
            r#"
@intrinsic("quazi.str_concat") unsafe fn allocate(first: str, second: str) str;
fn copy(text: str) Owner { unsafe { const data = allocate(text, ""); ret Owner { text: data }; } }
fn main() void { var copied = copy("literal"); copied.free(); }
"#,
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);
    }
}

/// Whether `place` is a field of a variable that other fields moved out of: it
/// is still in place (`eat(p.a); p.b = 1;`).
fn is_field_beside_moved(place: &Expr, env: &MoveEnv) -> bool {
    field_place(place).is_some_and(|(root, path)| {
        env.lookup(&root).is_some_and(|var| {
            let within = |inner: &str, outer: &str| inner == outer || inner.starts_with(&format!("{outer}."));
            var.moved_at.is_none()
                && !var.moved_fields.is_empty()
                && !var.moved_fields.iter().any(|(moved, _)| within(&path, moved) || within(moved, &path))
        })
    })
}

/// `root.a.b` as (`root`, `a.b`) when `expr` is a field chain on a local.
fn field_place(expr: &Expr) -> Option<(String, String)> {
    let ExprKind::Field { object, name } = &strip_groups(expr).node else {
        return None;
    };
    match &strip_groups(object).node {
        ExprKind::Ident(root) => Some((root.clone(), name.clone())),
        ExprKind::Field { .. } => {
            let (root, path) = field_place(object)?;
            Some((root, format!("{path}.{name}")))
        }
        _ => None,
    }
}

/// The first-level field name of a place `root.f...` (through any index
/// or further field projections).
fn first_field_name(place: &Expr) -> Option<&str> {
    match &strip_groups(place).node {
        ExprKind::Field { object, name } => match &strip_groups(object).node {
            ExprKind::Ident(_) => Some(name.as_str()),
            _ => first_field_name(object),
        },
        ExprKind::Index { object, .. } => first_field_name(object),
        _ => None,
    }
}

/// `a` and `b` name the same origin, whichever field of a root they reach.
fn same_origin_any_field(a: &ViewOrigin, b: &ViewOrigin) -> bool {
    let whole = |origin: &ViewOrigin| match origin.clone() {
        ViewOrigin::Owner(root) => ViewOrigin::Owner(OwnerRoot { field: None, ..root }),
        ViewOrigin::Parameter { slot, reference_root, closure } => ViewOrigin::Parameter {
            slot,
            reference_root: reference_root.map(|root| OwnerRoot { field: None, ..root }),
            closure,
        },
        other => other,
    };
    whole(a) == whole(b)
}

/// Whether `origin` is the storage of the reference variable `binding`
/// itself (its referent, reached through it).
fn root_is(origin: &ViewOrigin, binding: BindingId) -> bool {
    origin.storage_root().is_some_and(|root| root.binding == binding)
}

/// `root[k]` with an integer literal index: the root and the moved-path
/// `[k]` an element move records (D-048).
fn element_place(expr: &Expr) -> Option<(String, String)> {
    let ExprKind::Index { object, indices } = &strip_groups(expr).node else {
        return None;
    };
    let ExprKind::Ident(root) = &strip_groups(object).node else {
        return None;
    };
    let [index] = indices.as_slice() else { return None };
    let ExprKind::Literal(Literal::Int(index)) = strip_groups(index).node else {
        return None;
    };
    Some((root.clone(), format!("[{index}]")))
}

/// A scalar value cannot carry a reference or a view.
fn is_scalar_kind(ty: &TypeKind) -> bool {
    matches!(
        ty,
        TypeKind::Int8 | TypeKind::Int16 | TypeKind::Int32 | TypeKind::Int64
            | TypeKind::Uint8 | TypeKind::Uint16 | TypeKind::Uint32 | TypeKind::Uint64
            | TypeKind::Isize | TypeKind::Usize | TypeKind::Float16 | TypeKind::Float32
            | TypeKind::Float64 | TypeKind::Bool
    )
}

/// Every identifier a statement mentions, including nested blocks.
fn collect_stmt_identifiers(stmt: &Stmt, names: &mut Vec<String>) {
    use super::typecheck::collect_expr_identifiers as expr;
    let block = |block: &Block, names: &mut Vec<String>| {
        for statement in &block.stmts {
            collect_stmt_identifiers(statement, names);
        }
    };
    match &stmt.node {
        StmtKind::Var { name, value, .. } => {
            names.push(name.clone());
            if let Some(value) = value {
                expr(value, names);
            }
        }
        StmtKind::Const { name, value, .. } => {
            names.push(name.clone());
            expr(value, names);
        }
        StmtKind::Return(value) => {
            if let Some(value) = value {
                expr(value, names);
            }
        }
        StmtKind::If { condition, then_block, else_if, else_block } => {
            expr(condition, names);
            block(then_block, names);
            for (condition, body) in else_if {
                expr(condition, names);
                block(body, names);
            }
            if let Some(body) = else_block {
                block(body, names);
            }
        }
        StmtKind::For { kind, body } => {
            match kind {
                ForLoop::Each { vars, iter, .. } => {
                    names.extend(vars.iter().cloned());
                    match iter {
                        ForIter::Range { start, end, .. } => {
                            expr(start, names);
                            expr(end, names);
                        }
                        ForIter::Iter(value) => expr(value, names),
                    }
                }
                ForLoop::CStyle { init, condition, update } => {
                    if let Some(init) = init {
                        collect_stmt_identifiers(init, names);
                    }
                    if let Some(condition) = condition {
                        expr(condition, names);
                    }
                    if let Some(update) = update {
                        expr(update, names);
                    }
                }
                ForLoop::Cond { condition } => {
                    if let Some(condition) = condition {
                        expr(condition, names);
                    }
                }
            }
            block(body, names);
        }
        StmtKind::ExprStmt(value) => expr(value, names),
        StmtKind::CfgBlock { body, .. } | StmtKind::UnsafeBlock { body } => block(body, names),
        StmtKind::Break | StmtKind::Continue => {}
    }
}

/// The locals a statement may store a value into: declared bindings,
/// assignment targets, method receivers and `&x!` operands (roots only).
/// The locals a statement may store into (`names`), and the plain variables
/// it passes to calls (`arguments`): a `&T!` variable or a holder of
/// exclusive references passed by value can be stored through too.
fn collect_stmt_sinks(
    stmt: &Stmt,
    names: &mut Vec<String>,
    arguments: &mut Vec<String>,
    receiver_may_store: &dyn Fn(&Expr) -> bool,
) {
    fn root(expr: &Expr) -> Option<&str> {
        match &expr.node {
            ExprKind::Ident(name) => Some(name),
            ExprKind::Field { object, .. }
            | ExprKind::Index { object, .. }
            | ExprKind::Group(object)
            | ExprKind::Unary { expr: object, .. } => root(object),
            _ => None,
        }
    }
    fn expr_sinks(
        expr: &Expr,
        names: &mut Vec<String>,
        arguments: &mut Vec<String>,
        receiver_may_store: &dyn Fn(&Expr) -> bool,
    ) {
        match &expr.node {
            ExprKind::Assign { target, value } | ExprKind::CompoundAssign { target, value, .. } => {
                if let Some(name) = root(target) {
                    names.push(name.to_string());
                }
                expr_sinks(target, names, arguments, receiver_may_store);
                expr_sinks(value, names, arguments, receiver_may_store);
            }
            ExprKind::MethodCall { object, args, named_args, .. } => {
                // A shared receiver cannot be written through.
                if receiver_may_store(expr)
                    && let Some(name) = root(object)
                {
                    names.push(name.to_string());
                }
                expr_sinks(object, names, arguments, receiver_may_store);
                for argument in args.iter().chain(named_args.iter().map(|(_, value)| value)) {
                    // A field of a holder (`put(v, m.r)` with `m.r: &T!`)
                    // stores through the holder like the holder itself
                    // (review 2026-12-09).
                    if matches!(strip_groups(argument).node, ExprKind::Ident(_) | ExprKind::Field { .. })
                        && let Some(name) = root(argument)
                    {
                        arguments.push(name.to_string());
                    }
                    expr_sinks(argument, names, arguments, receiver_may_store);
                }
            }
            ExprKind::Unary { op: UnaryOpKind::RefMut, expr: inner } => {
                if let Some(name) = root(inner) {
                    names.push(name.to_string());
                }
                expr_sinks(inner, names, arguments, receiver_may_store);
            }
            ExprKind::Call { callee, args, named_args, .. } => {
                expr_sinks(callee, names, arguments, receiver_may_store);
                for argument in args.iter().chain(named_args.iter().map(|(_, value)| value)) {
                    // A field of a holder (`put(v, m.r)` with `m.r: &T!`)
                    // stores through the holder like the holder itself
                    // (review 2026-12-09).
                    if matches!(strip_groups(argument).node, ExprKind::Ident(_) | ExprKind::Field { .. })
                        && let Some(name) = root(argument)
                    {
                        arguments.push(name.to_string());
                    }
                    expr_sinks(argument, names, arguments, receiver_may_store);
                }
            }
            ExprKind::Group(inner)
            | ExprKind::Spread(inner)
            | ExprKind::Unary { expr: inner, .. }
            | ExprKind::Cast { expr: inner, .. }
            | ExprKind::IncDec { expr: inner, .. }
            | ExprKind::Try { expr: inner } => expr_sinks(inner, names, arguments, receiver_may_store),
            ExprKind::Binary { left, right, .. } => {
                expr_sinks(left, names, arguments, receiver_may_store);
                expr_sinks(right, names, arguments, receiver_may_store);
            }
            ExprKind::Field { object, .. } => expr_sinks(object, names, arguments, receiver_may_store),
            ExprKind::Index { object, indices } => {
                expr_sinks(object, names, arguments, receiver_may_store);
                for index in indices {
                    expr_sinks(index, names, arguments, receiver_may_store);
                }
            }
            ExprKind::StructInit { fields, .. } => {
                for (_, value) in fields {
                    expr_sinks(value, names, arguments, receiver_may_store);
                }
            }
            ExprKind::ArrayLit(elements) => {
                for element in elements {
                    expr_sinks(element, names, arguments, receiver_may_store);
                }
            }
            ExprKind::Match { scrutinee, arms } => {
                expr_sinks(scrutinee, names, arguments, receiver_may_store);
                for arm in arms {
                    expr_sinks(&arm.expr, names, arguments, receiver_may_store);
                    if let Some(guard) = &arm.guard {
                        expr_sinks(guard, names, arguments, receiver_may_store);
                    }
                }
            }
            // A closure may capture anything it mentions.
            ExprKind::Closure { body, .. } => {
                super::typecheck::collect_expr_identifiers(body, names);
            }
            // `"{(v = x.as_str()).len()}"` stores into `v`.
            ExprKind::Literal(_) => {
                for value in crate::parser::format::placeholder_values(expr) {
                    expr_sinks(&value, names, arguments, receiver_may_store);
                }
            }
            ExprKind::Ident(_) => {}
        }
    }
    let block = |block: &Block, names: &mut Vec<String>, arguments: &mut Vec<String>| {
        for statement in &block.stmts {
            collect_stmt_sinks(statement, names, arguments, receiver_may_store);
        }
    };
    match &stmt.node {
        StmtKind::Var { name, value, .. } => {
            names.push(name.clone());
            if let Some(value) = value {
                expr_sinks(value, names, arguments, receiver_may_store);
            }
        }
        StmtKind::Const { name, value, .. } => {
            names.push(name.clone());
            expr_sinks(value, names, arguments, receiver_may_store);
        }
        StmtKind::Return(value) => {
            if let Some(value) = value {
                expr_sinks(value, names, arguments, receiver_may_store);
            }
        }
        StmtKind::If { condition, then_block, else_if, else_block } => {
            expr_sinks(condition, names, arguments, receiver_may_store);
            block(then_block, names, arguments);
            for (condition, body) in else_if {
                expr_sinks(condition, names, arguments, receiver_may_store);
                block(body, names, arguments);
            }
            if let Some(body) = else_block {
                block(body, names, arguments);
            }
        }
        StmtKind::For { kind, body } => {
            match kind {
                ForLoop::Each { vars, iter, .. } => {
                    names.extend(vars.iter().cloned());
                    match iter {
                        ForIter::Range { start, end, .. } => {
                            expr_sinks(start, names, arguments, receiver_may_store);
                            expr_sinks(end, names, arguments, receiver_may_store);
                        }
                        ForIter::Iter(value) => expr_sinks(value, names, arguments, receiver_may_store),
                    }
                }
                ForLoop::CStyle { init, condition, update } => {
                    if let Some(init) = init {
                        collect_stmt_sinks(init, names, arguments, receiver_may_store);
                    }
                    if let Some(condition) = condition {
                        expr_sinks(condition, names, arguments, receiver_may_store);
                    }
                    if let Some(update) = update {
                        expr_sinks(update, names, arguments, receiver_may_store);
                    }
                }
                ForLoop::Cond { condition } => {
                    if let Some(condition) = condition {
                        expr_sinks(condition, names, arguments, receiver_may_store);
                    }
                }
            }
            block(body, names, arguments);
        }
        StmtKind::ExprStmt(value) => expr_sinks(value, names, arguments, receiver_may_store),
        StmtKind::CfgBlock { body, .. } | StmtKind::UnsafeBlock { body } => block(body, names, arguments),
        StmtKind::Break | StmtKind::Continue => {}
    }
}

/// Whether `ty` names one of `names` (a generic type parameter) anywhere.
fn mentions_type_name(ty: &TypeKind, names: &BTreeSet<&str>) -> bool {
    match ty {
        TypeKind::Named { name, type_args } => {
            names.contains(name.as_str()) || type_args.iter().any(|argument| mentions_type_name(&argument.node, names))
        }
        TypeKind::Ref { inner } | TypeKind::MutRef { inner } | TypeKind::RawPtr { inner, .. } => mentions_type_name(&inner.node, names),
        TypeKind::Array { elem_ty, .. } | TypeKind::Slice { elem_ty } | TypeKind::FlexibleArray { elem_ty } => {
            mentions_type_name(&elem_ty.node, names)
        }
        TypeKind::Fn { params, return_ty } => {
            params.iter().any(|param| mentions_type_name(&param.node, names)) || mentions_type_name(&return_ty.node, names)
        }
        _ => false,
    }
}

/// Every `&name` / `&name!` of a local in `body`, outside nested closures.
fn collect_slot_borrows(body: &Expr, out: &mut Vec<(String, Span)>) {
    struct Finder<'a>(&'a mut Vec<(String, Span)>);
    impl crate::parser::visit::MutVisitor for Finder<'_> {
        fn visit_expr(&mut self, expr: &mut Expr) {
            match &expr.node {
                ExprKind::Closure { .. } => return,
                ExprKind::Unary { op: UnaryOpKind::Ref | UnaryOpKind::RefMut, expr: inner } => {
                    if let ExprKind::Ident(name) = &strip_groups(inner).node {
                        self.0.push((name.clone(), expr.span));
                    }
                }
                _ => {}
            }
            crate::parser::visit::walk_expr(self, expr);
        }
    }
    let mut copy = body.clone();
    crate::parser::visit::MutVisitor::visit_expr(&mut Finder(out), &mut copy);
}

/// The target type of each impl method (`impl P[A, i32]`), by canonical
/// name: its type arguments may pin some of the struct's parameters.
pub(super) fn impl_method_targets(program: &Program) -> HashMap<String, TypeKind> {
    let mut targets = HashMap::new();
    for item in &program.items {
        if let ItemKind::Impl { for_ty, methods, .. } = &item.node {
            let type_name = crate::semantic::declare::type_kind_base_name(&for_ty.node);
            for method in methods {
                if let ItemKind::Fn { name, .. } = &method.node {
                    targets.insert(format!("{type_name}.{name}"), for_ty.node.clone());
                }
            }
        }
    }
    targets
}

/// Every function and impl method body the borrow pass checks, with the
/// impl's type name for methods (`@cfg`-disabled functions excluded).
fn borrow_checked_bodies(program: &Program) -> Vec<(&Item, Option<String>)> {
    let mut bodies = Vec::new();
    for item in &program.items {
        match &item.node {
            ItemKind::Fn { attributes, body: Some(_), .. } if super::item_should_include(attributes) => {
                bodies.push((item, None));
            }
            ItemKind::Impl { for_ty, methods, .. } => {
                let type_name = crate::semantic::declare::type_kind_base_name(&for_ty.node);
                for method in methods {
                    if matches!(&method.node, ItemKind::Fn { body: Some(_), .. }) {
                        bodies.push((method, Some(type_name.clone())));
                    }
                }
            }
            _ => {}
        }
    }
    bodies
}

/// The local at the root of a field/element path (`a`, `self.keys`, `w.v[0]`).
impl Analyzer {
    /// The local a field path (`g.a`, `g.inner.a`) projects by value from:
    /// no step and no root is a reference, so the path's contents are part of
    /// the local's value and hold no more than it holds.
    fn bc_owned_field_path_root<'e>(&self, expr: &'e Expr) -> Option<&'e str> {
        let by_value = |expr: &Expr| {
            self.bc_annotated_type(expr).is_some_and(|ty| {
                !matches!(
                    self.resolve_type_aliases(&ty),
                    TypeKind::Ref { .. } | TypeKind::MutRef { .. } | TypeKind::RawPtr { .. }
                )
            })
        };
        let mut place = strip_groups(expr);
        let mut fields = 0;
        while let ExprKind::Field { object, .. } = &place.node {
            if !by_value(place) {
                return None;
            }
            fields += 1;
            place = strip_groups(object);
        }
        match &place.node {
            ExprKind::Ident(name) if fields > 0 && by_value(place) => Some(name),
            _ => None,
        }
    }
}

fn place_root_ident(expr: &Expr) -> Option<&str> {
    let mut place = strip_groups(expr);
    while let ExprKind::Field { object, .. } | ExprKind::Index { object, .. } = &place.node {
        place = strip_groups(object);
    }
    match &place.node {
        ExprKind::Ident(name) => Some(name),
        _ => None,
    }
}
