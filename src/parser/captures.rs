// Quazi Programming Language
// Copyright (c) 2026 quazilang
// SPDX-License-Identifier: 0BSD

//! D-044: a closure that assigns (or exclusively borrows) a captured `var`
//! mutates it through an implicit `&n!` taken where the closure is created.
//!
//! The lowering is syntactic and runs after parsing, so analysis, the borrow
//! checker and code generation see the explicit form they already support:
//!
//! ```text
//! inc = || n += 1;      =>   const n'17 = &n!;  inc = || *n'17 += 1;
//! ```
//!
//! The hidden reference is declared immediately before the statement that
//! creates the closure; `n` stays exclusively borrowed while the closure (the
//! only user of the reference) is live. Inside the body `n.field`, `n.m()`,
//! `n[i]`, `&n` and `&n!` use the reference itself (field access, method
//! receivers and indexing see through references); every other use of `n`
//! becomes `*n'17`. A `'` cannot appear in source names, so the hidden name
//! never clashes with a user binding.
//!
//! Analysis keys annotations by span, so each synthetic node gets a span no
//! source expression has: the hidden `&n!` and its operand use prefixes of
//! the closure span (`closure.start .. closure.start + k`, shorter than the
//! closure), and the operand of each inserted `*` is zero-width.
//!
//! Exclusive method receivers (`|| w.bump()` with `self: &W!`) need types and
//! are not lowered here; analysis rejects them with a hint to write
//! `(&w!).bump()`, which this pass lowers.

use std::collections::HashMap;

use super::ast::*;

/// Lower every closure in `program` that mutates a captured `var`.
pub fn desugar_mutable_captures(program: &mut Program) {
    for item in &mut program.items {
        lower_item(item);
    }
}

fn lower_item(item: &mut Item) {
    match &mut item.node {
        ItemKind::Fn { params, body: Some(body), .. } => {
            let mut scopes = Scopes::default();
            scopes.push();
            for param in params.iter() {
                scopes.declare(&param.name, false);
            }
            lower_block(body, &mut scopes);
        }
        ItemKind::Impl { methods, .. } => {
            for method in methods {
                lower_item(method);
            }
        }
        _ => {}
    }
}

/// Lexical bindings of the function being lowered: `true` for a `var`.
#[derive(Default)]
struct Scopes(Vec<HashMap<String, bool>>);

impl Scopes {
    fn push(&mut self) {
        self.0.push(HashMap::new());
    }

    fn pop(&mut self) {
        self.0.pop();
    }

    fn declare(&mut self, name: &str, is_var: bool) {
        if let Some(scope) = self.0.last_mut() {
            scope.insert(name.to_string(), is_var);
        }
    }

    fn is_var(&self, name: &str) -> bool {
        self.0.iter().rev().find_map(|scope| scope.get(name)).copied().unwrap_or(false)
    }
}

fn lower_block(block: &mut Block, scopes: &mut Scopes) {
    scopes.push();
    let statements = std::mem::take(&mut block.stmts);
    for mut statement in statements {
        let mut hidden = Vec::new();
        lower_statement(&mut statement, scopes, &mut hidden);
        block.stmts.extend(hidden);
        block.stmts.push(statement);
    }
    scopes.pop();
}

/// Lower the closures of one statement; their hidden references go to
/// `hidden`, to be declared before it. Nested blocks lower their own.
fn lower_statement(statement: &mut Stmt, scopes: &mut Scopes, hidden: &mut Vec<Stmt>) {
    match &mut statement.node {
        StmtKind::Var { name, value, .. } => {
            if let Some(value) = value {
                lower_expr(value, scopes, hidden);
            }
            scopes.declare(name, true);
        }
        StmtKind::Const { name, value, .. } => {
            lower_expr(value, scopes, hidden);
            scopes.declare(name, false);
        }
        StmtKind::Return(Some(value)) | StmtKind::ExprStmt(value) => lower_expr(value, scopes, hidden),
        StmtKind::Return(None) | StmtKind::Break | StmtKind::Continue => {}
        StmtKind::If { condition, then_block, else_if, else_block } => {
            lower_expr(condition, scopes, hidden);
            for (condition, _) in else_if.iter_mut() {
                lower_expr(condition, scopes, hidden);
            }
            lower_block(then_block, scopes);
            for (_, block) in else_if.iter_mut() {
                lower_block(block, scopes);
            }
            if let Some(block) = else_block {
                lower_block(block, scopes);
            }
        }
        StmtKind::For { kind, body } => {
            scopes.push();
            match kind {
                ForLoop::Each { vars, iter, .. } => {
                    match iter {
                        ForIter::Range { start, end, .. } => {
                            lower_expr(start, scopes, hidden);
                            lower_expr(end, scopes, hidden);
                        }
                        ForIter::Iter(iterable) => lower_expr(iterable, scopes, hidden),
                    }
                    for var in vars.iter() {
                        // Mutable like a `var` (plan C20eo).
                        scopes.declare(var, true);
                    }
                }
                // A closure in a C-style header may capture the loop's own
                // variable, which does not exist before the loop: changing it
                // there is left to analysis, which rejects it. Changes of
                // outer variables are lowered (plan C20ep).
                ForLoop::CStyle { init, condition, update } => {
                    let mut own = Vec::new();
                    if let Some(init) = init {
                        if let StmtKind::Var { value: Some(value), .. }
                        | StmtKind::Const { value, .. }
                        | StmtKind::ExprStmt(value) = &mut init.node
                        {
                            lower_expr(value, scopes, hidden);
                        }
                        if let StmtKind::Var { name, .. } | StmtKind::Const { name, .. } = &init.node {
                            own.push(name.clone());
                        }
                    }
                    for header in [condition, update].into_iter().flatten() {
                        lower_expr_bound(header, scopes, &own, hidden);
                    }
                    if let Some(init) = init {
                        match &init.node {
                            StmtKind::Var { name, .. } => scopes.declare(name, true),
                            StmtKind::Const { name, .. } => scopes.declare(name, false),
                            _ => {}
                        }
                    }
                }
                ForLoop::Cond { condition } => {
                    if let Some(condition) = condition {
                        lower_expr(condition, scopes, hidden);
                    }
                }
            }
            lower_block(body, scopes);
            scopes.pop();
        }
        StmtKind::CfgBlock { body, .. } | StmtKind::UnsafeBlock { body } => lower_block(body, scopes),
    }
}

/// Find the outermost closures of `expr`; nested closures are part of their
/// enclosing closure's body (a mutation there mutates through it).
fn lower_expr(expr: &mut Expr, scopes: &Scopes, hidden: &mut Vec<Stmt>) {
    lower_expr_bound(expr, scopes, &[], hidden);
}

/// `bound` holds the names rebound by enclosing match arms: there they are
/// the arm's immutable bindings, not the outer `var`s (review 2026-12-14).
fn lower_expr_bound(expr: &mut Expr, scopes: &Scopes, bound: &[String], hidden: &mut Vec<Stmt>) {
    match &mut expr.node {
        ExprKind::Closure { params, body, .. } => {
            let mut excluded = bound.to_vec();
            excluded.extend(params.iter().cloned());
            lower_closure(expr.span, &excluded, body, scopes, hidden);
        }
        ExprKind::Match { scrutinee, arms } => {
            lower_expr_bound(scrutinee, scopes, bound, hidden);
            for arm in arms {
                let mut inner = bound.to_vec();
                inner.extend(collect_pattern_bindings(std::slice::from_ref(&arm.pattern)));
                if let Some(guard) = &mut arm.guard {
                    lower_expr_bound(guard, scopes, &inner, hidden);
                }
                lower_expr_bound(&mut arm.expr, scopes, &inner, hidden);
            }
        }
        _ => {
            for child in children_mut(expr) {
                lower_expr_bound(child, scopes, bound, hidden);
            }
        }
    }
}

/// `excluded`: the closure's parameters and names rebound around it.
fn lower_closure(span: Span, excluded: &[String], body: &mut Expr, scopes: &Scopes, hidden: &mut Vec<Stmt>) {
    let mut mutated = Vec::new();
    collect_mutated_roots(body, excluded, &mut mutated);
    let mut index = 0;
    for name in mutated {
        if !scopes.is_var(&name) {
            continue;
        }
        // Two distinct prefix spans per hidden reference, both shorter than
        // the closure itself.
        let reference_end = span.start + 1 + 2 * index;
        let operand_end = reference_end + 1;
        if operand_end >= span.end {
            break;
        }
        index += 1;
        let reference_name = format!("{name}'{}", span.start);
        let at = |end: usize| Span::new(span.line, span.col, span.start, end);
        let borrow = Spanned::new(
            ExprKind::Unary {
                op: UnaryOpKind::RefMut,
                expr: Box::new(Spanned::new(ExprKind::Ident(name.clone()), at(operand_end))),
            },
            at(reference_end),
        );
        hidden.push(Spanned::new(
            StmtKind::Const {
                name: reference_name.clone(),
                ty: None,
                value: borrow,
                attributes: Vec::new(),
            },
            at(reference_end),
        ));
        rewrite_uses(body, &name, &reference_name);
    }
}

/// Names of captured bindings the closure body assigns, increments or
/// borrows exclusively (`n = ..`, `n.f += ..`, `n[i]++`, `&n!`), in order of
/// first mutation. Closure parameters and names rebound inside the body
/// (nested closure parameters, match bindings) are not captures there.
fn collect_mutated_roots(expr: &Expr, bound: &[String], out: &mut Vec<String>) {
    let mut changes = Vec::new();
    collect_capture_changes(expr, bound, &mut changes);
    for (name, change) in changes {
        if matches!(change, CaptureChange::Place(_) | CaptureChange::Borrow { .. }) && !out.contains(&name) {
            out.push(name);
        }
    }
}

/// A way a closure body changes a name it does not bind.
pub enum CaptureChange {
    /// An assignment or `++`/`--` of this place.
    Place(Expr),
    /// `&place!`, written at `span`: of a reference-typed place it may be a
    /// reborrow of the referent (`bumpw(&r!)` for `r: &W!`). `copied`: the
    /// scrutinee of a `match` none of whose arms binds by `ref` (D-047), so
    /// the arms see copies of what it reaches, or the operand of `*`
    /// (`*(&r!)` is `r`); neither lends the place out.
    Borrow { place: Expr, span: Span, copied: bool },
    /// A method call on this receiver place (exclusive or not: the caller
    /// knows the types).
    Method { receiver: Expr, method: String },
}

/// The changes `body` makes to names outside `bound`, by root name, as
/// written (template text excluded: see `placeholder_arguments`). D-044
/// lowers the `Place` changes of a `var`; analysis decides with the types
/// whether a change reaches the captured value or only a referent.
pub fn capture_changes(body: &Expr, bound: &[String]) -> Vec<(String, CaptureChange)> {
    let mut out = Vec::new();
    collect_capture_changes(body, bound, &mut out);
    out
}

fn collect_capture_changes(expr: &Expr, bound: &[String], out: &mut Vec<(String, CaptureChange)>) {
    let free_root = |place: &Expr| place_root(place).filter(|name| !bound.iter().any(|bound| bound == name)).map(str::to_string);
    // `*(&r!)` is the place `r` itself, `(&p!).f` the place `p.f`: the
    // borrow lends nothing out (what changes the place is recorded by the
    // assignment, `++` or call around it).
    let borrowed_place = match &expr.node {
        ExprKind::Unary { op: UnaryOpKind::Deref, expr: inner }
        | ExprKind::Field { object: inner, .. }
        | ExprKind::Index { object: inner, .. } => match &ungrouped(inner).node {
            ExprKind::Unary { op: UnaryOpKind::RefMut, expr: place } => Some((inner, place)),
            _ => None,
        },
        _ => None,
    };
    // `(&p!).method(..)` calls the method on `p`: whether it changes `p`
    // depends on its receiver, as for `p.method(..)`.
    if let ExprKind::MethodCall { object, method, args, named_args, .. } = &expr.node
        && let ExprKind::Unary { op: UnaryOpKind::RefMut, expr: place } = &ungrouped(object).node
    {
        if let Some(name) = free_root(place) {
            out.push((name.clone(), CaptureChange::Method { receiver: place.as_ref().clone(), method: method.clone() }));
            out.push((name, CaptureChange::Borrow { place: place.as_ref().clone(), span: object.span, copied: true }));
        }
        collect_capture_changes(place, bound, out);
        for argument in args.iter().chain(named_args.iter().map(|(_, argument)| argument)) {
            collect_capture_changes(argument, bound, out);
        }
        return;
    }
    if let Some((borrow, place)) = borrowed_place {
        if let Some(name) = free_root(place) {
            out.push((name, CaptureChange::Borrow { place: place.as_ref().clone(), span: borrow.span, copied: true }));
        }
        collect_capture_changes(place, bound, out);
        if let ExprKind::Index { indices, .. } = &expr.node {
            for index in indices {
                collect_capture_changes(index, bound, out);
            }
        }
        return;
    }
    // `(&r!)`: analysis annotates the outermost parentheses (an argument's
    // auto-deref, a `match` scrutinee), so the borrow is recorded there.
    let core = ungrouped(expr);
    if !std::ptr::eq(core, expr)
        && let ExprKind::Unary { op: UnaryOpKind::RefMut, expr: place } = &core.node
    {
        if let Some(name) = free_root(place) {
            out.push((name, CaptureChange::Borrow { place: place.as_ref().clone(), span: expr.span, copied: false }));
        }
        collect_capture_changes(place, bound, out);
        return;
    }
    match &expr.node {
        ExprKind::Assign { target, .. } | ExprKind::CompoundAssign { target, .. } => {
            if let Some(name) = free_root(target) {
                out.push((name, CaptureChange::Place(target.as_ref().clone())));
            }
        }
        ExprKind::IncDec { expr: place, .. } => {
            if let Some(name) = free_root(place) {
                out.push((name, CaptureChange::Place(place.as_ref().clone())));
            }
        }
        ExprKind::Unary { op: UnaryOpKind::RefMut, expr: place } => {
            if let Some(name) = free_root(place) {
                out.push((name, CaptureChange::Borrow { place: place.as_ref().clone(), span: expr.span, copied: false }));
            }
        }
        ExprKind::MethodCall { object, method, .. } => {
            if let Some(name) = free_root(object) {
                out.push((name, CaptureChange::Method { receiver: object.as_ref().clone(), method: method.clone() }));
            }
        }
        _ => {}
    }
    match &expr.node {
        ExprKind::Closure { params, body, .. } => {
            let mut inner = bound.to_vec();
            inner.extend(params.iter().cloned());
            collect_capture_changes(body, &inner, out);
        }
        ExprKind::Match { scrutinee, arms } => {
            let first = out.len();
            collect_capture_changes(scrutinee, bound, out);
            let by_ref = arms
                .iter()
                .any(|arm| !super::ast::pattern_ref_bindings(&arm.pattern).is_empty());
            if !by_ref
                && let Some((_, CaptureChange::Borrow { span, copied, .. })) = out.get_mut(first)
                && *span == scrutinee.span
            {
                *copied = true;
            }
            for arm in arms {
                let mut inner = bound.to_vec();
                inner.extend(collect_pattern_bindings(std::slice::from_ref(&arm.pattern)));
                if let Some(guard) = &arm.guard {
                    collect_capture_changes(guard, &inner, out);
                }
                collect_capture_changes(&arm.expr, &inner, out);
            }
        }
        _ => {
            for child in children(expr) {
                collect_capture_changes(child, bound, out);
            }
        }
    }
}

/// Whether `block` may change `name` or part of it, also through a closure,
/// a method call (its receiver may be exclusive) or template text. A name
/// rebound in the block counts too.
pub fn block_may_change(block: &Block, name: &str) -> bool {
    let changes = |expr: &Expr| {
        capture_changes(expr, &[]).iter().any(|(root, _)| root == name)
            || placeholder_arguments(expr, &[])
                .iter()
                .any(|(argument, _)| capture_changes(argument, &[]).iter().any(|(root, _)| root == name))
    };
    block.stmts.iter().any(|statement| statement_may_change(statement, name, &changes))
}

fn statement_may_change(statement: &Stmt, name: &str, changes: &dyn Fn(&Expr) -> bool) -> bool {
    match &statement.node {
        StmtKind::Var { value, .. } => value.as_ref().is_some_and(changes),
        StmtKind::Const { value, .. } | StmtKind::ExprStmt(value) => changes(value),
        StmtKind::Return(value) => value.as_ref().is_some_and(changes),
        StmtKind::Break | StmtKind::Continue => false,
        StmtKind::If { condition, then_block, else_if, else_block } => {
            changes(condition)
                || block_may_change(then_block, name)
                || else_if.iter().any(|(condition, block)| changes(condition) || block_may_change(block, name))
                || else_block.as_ref().is_some_and(|block| block_may_change(block, name))
        }
        StmtKind::For { kind, body } => {
            let header = match kind {
                ForLoop::Each { iter: ForIter::Range { start, end, .. }, .. } => changes(start) || changes(end),
                ForLoop::Each { iter: ForIter::Iter(iterable), .. } => changes(iterable),
                ForLoop::CStyle { init, condition, update } => {
                    init.as_ref().is_some_and(|init| statement_may_change(init, name, changes))
                        || condition.as_ref().is_some_and(changes)
                        || update.as_ref().is_some_and(changes)
                }
                ForLoop::Cond { condition } => condition.as_ref().is_some_and(changes),
            };
            header || block_may_change(body, name)
        }
        StmtKind::CfgBlock { body, .. } | StmtKind::UnsafeBlock { body } => block_may_change(body, name),
    }
}

/// The places `root.a.b` with two or more fields named in `block`, by root.
pub(crate) fn nested_field_chains(block: &Block, chains: &mut HashMap<String, Vec<Expr>>) {
    for statement in &block.stmts {
        nested_field_chains_of(statement, chains);
    }
}

fn nested_field_chains_of(statement: &Stmt, chains: &mut HashMap<String, Vec<Expr>>) {
    match &statement.node {
        StmtKind::Const { value, .. }
        | StmtKind::ExprStmt(value)
        | StmtKind::Var { value: Some(value), .. }
        | StmtKind::Return(Some(value)) => nested_field_chains_in(value, chains),
        StmtKind::Var { value: None, .. } | StmtKind::Return(None) | StmtKind::Break | StmtKind::Continue => {}
        StmtKind::If { condition, then_block, else_if, else_block } => {
            nested_field_chains_in(condition, chains);
            nested_field_chains(then_block, chains);
            for (condition, block) in else_if {
                nested_field_chains_in(condition, chains);
                nested_field_chains(block, chains);
            }
            if let Some(block) = else_block {
                nested_field_chains(block, chains);
            }
        }
        StmtKind::For { kind, body } => {
            match kind {
                ForLoop::Each { iter: ForIter::Range { start, end, .. }, .. } => {
                    nested_field_chains_in(start, chains);
                    nested_field_chains_in(end, chains);
                }
                ForLoop::Each { iter: ForIter::Iter(iterable), .. } => nested_field_chains_in(iterable, chains),
                ForLoop::CStyle { init, condition, update } => {
                    if let Some(init) = init {
                        nested_field_chains_of(init, chains);
                    }
                    condition.iter().chain(update).for_each(|value| nested_field_chains_in(value, chains));
                }
                ForLoop::Cond { condition } => condition.iter().for_each(|value| nested_field_chains_in(value, chains)),
            }
            nested_field_chains(body, chains);
        }
        StmtKind::CfgBlock { body, .. } | StmtKind::UnsafeBlock { body } => nested_field_chains(body, chains),
    }
}

/// `nested_field_chains` of the places named in `expr`.
pub(crate) fn nested_field_chains_in(expr: &Expr, chains: &mut HashMap<String, Vec<Expr>>) {
    if let ExprKind::Field { object, .. } = &expr.node
        && matches!(ungrouped(object).node, ExprKind::Field { .. })
        && let Some(root) = place_root(expr)
    {
        chains.entry(root.to_string()).or_default().push(expr.clone());
    }
    for child in children(expr) {
        nested_field_chains_in(child, chains);
    }
}

/// Every `{...}` placeholder of a string literal in `body` (nested ones too),
/// with the names bound around it (closure parameters, match bindings) on
/// top of `bound`.
pub fn placeholder_arguments(body: &Expr, bound: &[String]) -> Vec<(Expr, Vec<String>)> {
    let mut out = Vec::new();
    collect_placeholder_arguments(body, bound, &mut out);
    out
}

fn collect_placeholder_arguments(expr: &Expr, bound: &[String], out: &mut Vec<(Expr, Vec<String>)>) {
    match &expr.node {
        ExprKind::Literal(Literal::String(_)) => {
            if let Some(expanded) = super::format::expand_format_call_args(std::slice::from_ref(expr)) {
                for placeholder in expanded.args {
                    collect_placeholder_arguments(&placeholder, bound, out);
                    out.push((placeholder, bound.to_vec()));
                }
            }
        }
        ExprKind::Closure { params, body, .. } => {
            let mut inner = bound.to_vec();
            inner.extend(params.iter().cloned());
            collect_placeholder_arguments(body, &inner, out);
        }
        ExprKind::Match { scrutinee, arms } => {
            collect_placeholder_arguments(scrutinee, bound, out);
            for arm in arms {
                let mut inner = bound.to_vec();
                inner.extend(collect_pattern_bindings(std::slice::from_ref(&arm.pattern)));
                if let Some(guard) = &arm.guard {
                    collect_placeholder_arguments(guard, &inner, out);
                }
                collect_placeholder_arguments(&arm.expr, &inner, out);
            }
        }
        _ => {
            for child in children(expr) {
                collect_placeholder_arguments(child, bound, out);
            }
        }
    }
}

/// The binding a place expression (`n`, `n.f`, `n[i]`, `(n)`) is rooted at.
fn place_root(expr: &Expr) -> Option<&str> {
    match &expr.node {
        ExprKind::Ident(name) => Some(name),
        // `(&p!).f` is the place `p.f`, and so is `(p as T).f`: only a cast
        // to the type `p` has already leads to a field.
        ExprKind::Field { object, .. } | ExprKind::Index { object, .. } => match &ungrouped(object).node {
            ExprKind::Unary { op: UnaryOpKind::RefMut, expr: place } | ExprKind::Cast { expr: place, .. } => {
                place_root(place)
            }
            _ => place_root(object),
        },
        // A cast that is itself the target or the operand of `&place!`
        // (`(y.s as String) = v`, `&(a as Array[i64])!`, plan C20kn).
        ExprKind::Group(object) | ExprKind::Cast { expr: object, .. } => place_root(object),
        // `*(&p!)` is the place `p` (a shared `*(&p)` is read-only and
        // keeps its own errors).
        ExprKind::Unary { op: UnaryOpKind::Deref, expr: inner } => match &ungrouped(inner).node {
            ExprKind::Unary { op: UnaryOpKind::RefMut, expr: place } => place_root(place),
            _ => None,
        },
        _ => None,
    }
}

/// `expr` without enclosing parentheses.
fn ungrouped(mut expr: &Expr) -> &Expr {
    while let ExprKind::Group(inner) = &expr.node {
        expr = inner;
    }
    expr
}

/// Replace the captured `name` with the hidden reference inside a closure
/// body, leaving regions where `name` is rebound untouched.
fn rewrite_uses(expr: &mut Expr, name: &str, reference: &str) {
    let is_name = |expr: &Expr| matches!(&expr.node, ExprKind::Ident(ident) if ident == name);
    match &mut expr.node {
        ExprKind::Ident(ident) if ident == name => {
            // `*reference`: the operand gets a zero-width span of its own.
            let span = expr.span;
            let operand = Spanned::new(
                ExprKind::Ident(reference.to_string()),
                Span::new(span.line, span.col, span.start, span.start),
            );
            expr.node = ExprKind::Unary { op: UnaryOpKind::Deref, expr: Box::new(operand) };
        }
        ExprKind::Unary { op: UnaryOpKind::Ref | UnaryOpKind::RefMut, expr: operand } if is_name(operand) => {
            expr.node = ExprKind::Ident(reference.to_string());
        }
        ExprKind::Field { object, .. } | ExprKind::Index { object, .. } | ExprKind::MethodCall { object, .. }
            if is_name(object) =>
        {
            object.node = ExprKind::Ident(reference.to_string());
            for child in children_mut(expr) {
                if !is_reference(child, reference) {
                    rewrite_uses(child, name, reference);
                }
            }
        }
        ExprKind::Closure { params, body, .. } => {
            if !params.iter().any(|param| param == name) {
                rewrite_uses(body, name, reference);
            }
        }
        ExprKind::Match { scrutinee, arms } => {
            rewrite_uses(scrutinee, name, reference);
            for arm in arms {
                if collect_pattern_bindings(std::slice::from_ref(&arm.pattern)).iter().any(|bound| bound == name) {
                    continue;
                }
                if let Some(guard) = &mut arm.guard {
                    rewrite_uses(guard, name, reference);
                }
                rewrite_uses(&mut arm.expr, name, reference);
            }
        }
        _ => {
            for child in children_mut(expr) {
                rewrite_uses(child, name, reference);
            }
        }
    }
}

fn is_reference(expr: &Expr, reference: &str) -> bool {
    matches!(&expr.node, ExprKind::Ident(ident) if ident == reference)
}

/// Direct sub-expressions of `expr`. The patterns of a match rebind names:
/// callers that care walk its arms themselves.
pub(crate) fn children(expr: &Expr) -> Vec<&Expr> {
    match &expr.node {
        ExprKind::Literal(_) | ExprKind::Ident(_) => Vec::new(),
        ExprKind::Group(inner) | ExprKind::Spread(inner) | ExprKind::Try { expr: inner } => vec![inner],
        ExprKind::Unary { expr, .. } | ExprKind::Cast { expr, .. } | ExprKind::IncDec { expr, .. } => vec![expr],
        ExprKind::Binary { left, right, .. } => vec![left, right],
        ExprKind::Assign { target, value } | ExprKind::CompoundAssign { target, value, .. } => vec![target, value],
        ExprKind::Call { callee, args, named_args, .. } => std::iter::once(callee.as_ref())
            .chain(args.iter())
            .chain(named_args.iter().map(|(_, arg)| arg))
            .collect(),
        ExprKind::Field { object, .. } => vec![object],
        ExprKind::StructInit { fields, .. } => fields.iter().map(|(_, value)| value).collect(),
        ExprKind::MethodCall { object, args, named_args, .. } => std::iter::once(object.as_ref())
            .chain(args.iter())
            .chain(named_args.iter().map(|(_, arg)| arg))
            .collect(),
        ExprKind::Match { scrutinee, arms } => std::iter::once(scrutinee.as_ref())
            .chain(arms.iter().flat_map(|arm| arm.guard.iter().chain(std::iter::once(&arm.expr))))
            .collect(),
        ExprKind::ArrayLit(elements) => elements.iter().collect(),
        ExprKind::Index { object, indices } => std::iter::once(object.as_ref()).chain(indices.iter()).collect(),
        ExprKind::Closure { body, .. } => vec![body],
    }
}

fn children_mut(expr: &mut Expr) -> Vec<&mut Expr> {
    match &mut expr.node {
        ExprKind::Literal(_) | ExprKind::Ident(_) => Vec::new(),
        ExprKind::Group(inner) | ExprKind::Spread(inner) | ExprKind::Try { expr: inner } => vec![inner],
        ExprKind::Unary { expr, .. } | ExprKind::Cast { expr, .. } | ExprKind::IncDec { expr, .. } => vec![expr],
        ExprKind::Binary { left, right, .. } => vec![left, right],
        ExprKind::Assign { target, value } | ExprKind::CompoundAssign { target, value, .. } => vec![target, value],
        ExprKind::Call { callee, args, named_args, .. } => std::iter::once(callee.as_mut())
            .chain(args.iter_mut())
            .chain(named_args.iter_mut().map(|(_, arg)| arg))
            .collect(),
        ExprKind::Field { object, .. } => vec![object],
        ExprKind::StructInit { fields, .. } => fields.iter_mut().map(|(_, value)| value).collect(),
        ExprKind::MethodCall { object, args, named_args, .. } => std::iter::once(object.as_mut())
            .chain(args.iter_mut())
            .chain(named_args.iter_mut().map(|(_, arg)| arg))
            .collect(),
        ExprKind::Match { scrutinee, arms } => std::iter::once(scrutinee.as_mut())
            .chain(arms.iter_mut().flat_map(|arm| arm.guard.iter_mut().chain(std::iter::once(&mut arm.expr))))
            .collect(),
        ExprKind::ArrayLit(elements) => elements.iter_mut().collect(),
        ExprKind::Index { object, indices } => std::iter::once(object.as_mut()).chain(indices.iter_mut()).collect(),
        ExprKind::Closure { body, .. } => vec![body],
    }
}

/// `message` with every hidden reference name (`n'17`) shown as `n`.
pub fn display_message(message: &str) -> std::borrow::Cow<'_, str> {
    if !message.contains('\'') {
        return std::borrow::Cow::Borrowed(message);
    }
    let mut out = String::with_capacity(message.len());
    let mut rest = message;
    while let Some(quote) = rest.find('\'') {
        let digits = rest[quote + 1..].bytes().take_while(u8::is_ascii_digit).count();
        let after_identifier = rest[..quote].chars().next_back().is_some_and(|c| c.is_alphanumeric() || c == '_');
        out.push_str(&rest[..quote]);
        if digits > 0 && after_identifier {
            rest = &rest[quote + 1 + digits..];
        } else {
            out.push('\'');
            rest = &rest[quote + 1..];
        }
    }
    out.push_str(rest);
    std::borrow::Cow::Owned(out)
}
