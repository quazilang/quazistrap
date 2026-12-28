// Quazi Programming Language
// Copyright (c) 2026 quazilang
// SPDX-License-Identifier: 0BSD

//! Source rewrites that need values of module constants before the final
//! semantic analysis:
//!
//! - D-033 fixed-array lengths: the parser turns `[T; EXPR]` into
//!   `[T; placeholder]` plus a hidden module constant
//!   `__array_len_<id>: usize = EXPR`. Array types are needed while
//!   declarations are processed, before function bodies (and so D-032
//!   constant evaluation) are checked.
//! - Named constants in patterns (`LIMIT =>`, `limits.MAX =>`): the analysis
//!   records which patterns name a module constant (scoping decides, a local
//!   binding shadows it), and they become literal patterns, so code
//!   generation, exhaustiveness and ownership see ordinary literals.
//! - `(*r).field` of a reference `r` to a value that is not `Copy`: it names
//!   the referent's field, as `r.field` does, and becomes that.
//! - `x as T` of an owned `x: T` is `x`: it moves what `x` moves.
//!
//! A first analysis (with every length placeholder set to 1) evaluates the
//! constants; when it finds something to rewrite, the rewritten program is
//! analyzed again. A program with neither is analyzed once.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use crate::parser::ast::{
    Expr, ExprKind, ItemKind, LiteralValue, Pattern, PatternKind, Program, Span, Type, TypeKind,
    UnaryOpKind,
};
use crate::parser::{accessed, unresolved_array_length_id};
use crate::parser::visit::{self, MutVisitor};

use super::types::{ConstValue, OperatorCall, SemanticError, SemanticReport};

/// Whether `name` is a hidden array-length constant.
pub(crate) fn is_array_length_const(name: &str) -> bool {
    name.rsplit('.').next().is_some_and(|last| last.starts_with("__array_len_"))
}

struct Rewrite<'a> {
    /// Length by placeholder id; `None` sets every placeholder to 1.
    lengths: Option<&'a HashMap<u64, u64>>,
    /// Literal by the span of a pattern that names a constant.
    patterns: &'a HashMap<(usize, usize), LiteralValue>,
    /// Spans of upper-case patterns that bind a shadowing local's name.
    bindings: &'a [Span],
    /// D-035 operator expressions lowered into calls, by span.
    operators: &'a HashMap<(usize, usize), OperatorCall>,
    /// `*r` whose access goes through `r` itself.
    referents: &'a HashSet<(usize, usize)>,
    /// Casts of an owned value to its own type.
    identity_casts: &'a HashSet<(usize, usize)>,
}

impl MutVisitor for Rewrite<'_> {
    fn visit_type(&mut self, ty: &mut Type) {
        if let TypeKind::Array { len, .. } = &mut ty.node
            && let Some(id) = unresolved_array_length_id(*len)
        {
            *len = self.lengths.and_then(|lengths| lengths.get(&id).copied()).unwrap_or(1);
        }
        visit::walk_type(self, ty);
    }

    fn visit_expr(&mut self, expr: &mut Expr) {
        if self.identity_casts.contains(&(expr.span.start, expr.span.end))
            && let ExprKind::Cast { expr: inner, .. } = &mut expr.node
        {
            let inner = std::mem::replace(inner.as_mut(), Expr::new(ExprKind::Ident(String::new()), expr.span));
            *expr = inner;
            return self.visit_expr(expr);
        }
        if !self.referents.is_empty()
            && let ExprKind::Field { object, .. } | ExprKind::Index { object, .. } | ExprKind::MethodCall { object, .. } =
                &mut expr.node
        {
            self.access_through_reference(object);
        }
        if let Some(call) = self.operators.get(&(expr.span.start, expr.span.end))
            && let ExprKind::Binary { left, right, .. } = &mut expr.node
        {
            let left = std::mem::replace(left.as_mut(), Expr::new(ExprKind::Ident(String::new()), expr.span));
            let right = std::mem::replace(right.as_mut(), Expr::new(ExprKind::Ident(String::new()), expr.span));
            expr.node = match call {
                OperatorCall::Append { .. } => unreachable!("only compound assignments append"),
                OperatorCall::Function(name) => ExprKind::Call {
                    // A zero-width span keeps the callee's annotation apart
                    // from the call's.
                    callee: Box::new(Expr::new(
                        ExprKind::Ident(name.clone()),
                        Span::new(expr.span.line, expr.span.col, expr.span.start, expr.span.start),
                    )),
                    type_args: Vec::new(),
                    args: vec![left, right],
                    named_args: Vec::new(),
                },
                OperatorCall::Method(method) => ExprKind::MethodCall {
                    object: Box::new(left),
                    method: method.clone(),
                    type_args: Vec::new(),
                    args: vec![right],
                    named_args: Vec::new(),
                },
            };
        }
        if let Some(call) = self.operators.get(&(expr.span.start, expr.span.end))
            && let ExprKind::CompoundAssign { target, value, .. } = &mut expr.node
        {
            if let OperatorCall::Append { owned_value } = call {
                let place = std::mem::replace(target.as_mut(), Expr::new(ExprKind::Ident(String::new()), expr.span));
                let mut value = std::mem::replace(value.as_mut(), Expr::new(ExprKind::Ident(String::new()), expr.span));
                if *owned_value {
                    let span = value.span;
                    value = Expr::new(
                        ExprKind::MethodCall {
                            object: Box::new(value),
                            method: "as_str".to_string(),
                            type_args: Vec::new(),
                            args: Vec::new(),
                            named_args: Vec::new(),
                        },
                        Span::new(span.line, span.col, span.start, span.end + 1),
                    );
                }
                expr.node = ExprKind::MethodCall {
                    object: Box::new(place),
                    method: "push_str".to_string(),
                    type_args: Vec::new(),
                    args: vec![value],
                    named_args: Vec::new(),
                };
                visit::walk_expr(self, expr);
                return;
            }
            // `t += v` is `t = t + v`.
            let place = target.as_ref().clone();
            let value = std::mem::replace(value.as_mut(), Expr::new(ExprKind::Ident(String::new()), expr.span));
            let combined = match call {
                OperatorCall::Append { .. } => unreachable!("handled above"),
                OperatorCall::Function(name) => ExprKind::Call {
                    callee: Box::new(Expr::new(
                        ExprKind::Ident(name.clone()),
                        Span::new(expr.span.line, expr.span.col, expr.span.start, expr.span.start),
                    )),
                    type_args: Vec::new(),
                    args: vec![place, value],
                    named_args: Vec::new(),
                },
                OperatorCall::Method(method) => ExprKind::MethodCall {
                    object: Box::new(place),
                    method: method.clone(),
                    type_args: Vec::new(),
                    args: vec![value],
                    named_args: Vec::new(),
                },
            };
            // The new value expression gets a span of its own (the value's
            // end), apart from the assignment's.
            let span = Span::new(expr.span.line, expr.span.col, expr.span.start + 1, expr.span.end);
            let target = std::mem::replace(target.as_mut(), Expr::new(ExprKind::Ident(String::new()), expr.span));
            expr.node = ExprKind::Assign { target: Box::new(target), value: Box::new(Expr::new(combined, span)) };
        }
        visit::walk_expr(self, expr);
        // A cast removed from a parenthesised place (`(z as T).field`)
        // leaves the place itself.
        if !self.identity_casts.is_empty()
            && let ExprKind::Field { object: place, .. }
            | ExprKind::Index { object: place, .. }
            | ExprKind::MethodCall { object: place, .. }
            | ExprKind::Assign { target: place, .. }
            | ExprKind::CompoundAssign { target: place, .. }
            | ExprKind::IncDec { expr: place, .. } = &mut expr.node
            && matches!(place.node, ExprKind::Group(_))
        {
            let group = std::mem::replace(place.as_mut(), Expr::new(ExprKind::Ident(String::new()), expr.span));
            **place = accessed(group);
        }
    }

    fn visit_pattern(&mut self, pattern: &mut Pattern) {
        if let Some(literal) = self.patterns.get(&(pattern.span.start, pattern.span.end)) {
            pattern.node = PatternKind::Literal(literal.clone());
            return;
        }
        if self.bindings.contains(&pattern.span)
            && let PatternKind::Variant { variant, .. } = &pattern.node
        {
            pattern.node = PatternKind::Bind(variant.clone());
            return;
        }
        visit::walk_pattern(self, pattern);
    }
}

impl Rewrite<'_> {
    /// `(*r).field` is `r.field`.
    fn access_through_reference(&self, object: &mut Expr) {
        let mut place = &*object;
        while let ExprKind::Group(inner) = &place.node {
            place = inner;
        }
        if !self.referents.contains(&(place.span.start, place.span.end))
            || !matches!(place.node, ExprKind::Unary { op: UnaryOpKind::Deref, .. })
        {
            return;
        }
        let empty = Expr::new(ExprKind::Ident(String::new()), object.span);
        let mut place = std::mem::replace(object, empty);
        while let ExprKind::Group(inner) = place.node {
            place = *inner;
        }
        if let ExprKind::Unary { expr: reference, .. } = place.node {
            *object = accessed(*reference);
        }
    }
}

fn rewritten(
    program: &Program,
    lengths: Option<&HashMap<u64, u64>>,
    patterns: &HashMap<(usize, usize), LiteralValue>,
    bindings: &[Span],
    operators: &HashMap<(usize, usize), OperatorCall>,
    referents: &HashSet<(usize, usize)>,
    identity_casts: &HashSet<(usize, usize)>,
) -> Program {
    let mut program = program.clone();
    if lengths.is_some() {
        program.items.retain(|item| {
            !matches!(&item.node, ItemKind::Const { name, .. } if is_array_length_const(name))
        });
    }
    let mut visitor = Rewrite { lengths, patterns, bindings, operators, referents, identity_casts };
    for item in &mut program.items {
        visitor.visit_item(item);
    }
    program
}

fn constant_value(report: &SemanticReport, name: &str) -> Option<ConstValue> {
    report
        .symbol_table
        .entries
        .iter()
        .find(|entry| entry.name == name || entry.name.ends_with(&format!(".{name}")))
        .and_then(|entry| entry.symbol.const_value.clone())
}

fn literal(value: ConstValue) -> LiteralValue {
    match value {
        // A negative integer compares by its 64-bit pattern.
        ConstValue::Int(raw) => LiteralValue::Int(raw as u64),
        ConstValue::Float(value) => LiteralValue::Float(value),
        ConstValue::Bool(value) => LiteralValue::Bool(value),
        ConstValue::String(text) => LiteralValue::Str(text),
    }
}

/// Analyze `program` with `analyze` after the rewrites above. Returns the
/// program code generation must use and its report; when a length or a
/// constant pattern cannot be evaluated, the program is returned unchanged
/// with the report explaining why.
pub fn resolve_compile_time_constants<'a>(
    program: &'a Program,
    analyze: impl Fn(&Program) -> SemanticReport,
) -> (Cow<'a, Program>, SemanticReport) {
    let hidden: Vec<(u64, &str, Span)> = program
        .items
        .iter()
        .filter_map(|item| match &item.node {
            ItemKind::Const { name, value, .. } if is_array_length_const(name) => {
                let id = name.rsplit("__array_len_").next()?.parse().ok()?;
                Some((id, name.as_str(), value.span))
            }
            _ => None,
        })
        .collect();
    let no_patterns = HashMap::new();
    let mut report = if hidden.is_empty() {
        analyze(program)
    } else {
        analyze(&rewritten(program, None, &no_patterns, &[], &HashMap::new(), &HashSet::new(), &HashSet::new()))
    };
    if hidden.is_empty()
        && report.const_patterns.is_empty()
        && report.variant_bindings.is_empty()
        && report.operator_calls.is_empty()
        && report.referent_places.is_empty()
        && report.identity_casts.is_empty()
    {
        return (Cow::Borrowed(program), report);
    }
    // Errors inside a length expression (an unknown name, a value out of
    // `usize` range, an evaluation failure) make that length unknown.
    let inside = |span: Span| {
        hidden
            .iter()
            .any(|(_, _, value)| span.start >= value.start && span.end <= value.end)
    };
    let length_errors: Vec<_> = report
        .errors
        .iter()
        .filter(|error| inside(error.span))
        .cloned()
        .map(|mut error| {
            // Lengths are evaluated with the module's constants.
            if error.code == "S04" && error.message.starts_with("unknown identifier") {
                error.message.push_str(" (an array length may use module-level constants, not local ones)");
            }
            error
        })
        .collect();
    if !length_errors.is_empty() {
        // Keep why a constant the length reads failed (`N = d(10)` panics).
        let causes = report.errors.iter().filter(|error| {
            !inside(error.span) && error.message.contains("must be known at compile time")
        });
        report.errors = causes.cloned().chain(length_errors).collect();
        return (Cow::Borrowed(program), report);
    }
    let mut lengths = HashMap::new();
    for (id, name, _) in &hidden {
        // A `usize` constant above `i64::MAX` is stored by its 64-bit
        // pattern; the hidden constant's `usize` type range-checks the value.
        if let Some(ConstValue::Int(raw)) = constant_value(&report, name) {
            lengths.insert(*id, raw as u64);
        }
    }
    let mut patterns = HashMap::new();
    for (span, name) in &report.const_patterns {
        if let Some(value) = constant_value(&report, name) {
            patterns.insert((span.start, span.end), literal(value));
        }
    }
    if lengths.len() < hidden.len() || patterns.len() < report.const_patterns.len() {
        // A constant without a value: its own error explains why (or every
        // error, when none names an array length).
        let about_lengths: Vec<_> = report
            .errors
            .iter()
            .filter(|error| error.message.contains("array length"))
            .cloned()
            .collect();
        if !about_lengths.is_empty() {
            report.errors = about_lengths;
        }
        if report.errors.is_empty() {
            // Never compile with the placeholder lengths.
            for (id, _, span) in &hidden {
                if !lengths.contains_key(id) {
                    report.errors.push(SemanticError {
                        code: "S06",
                        message: "cannot evaluate this array length at compile time".to_string(),
                        span: *span,
                    });
                }
            }
            for (span, name) in &report.const_patterns {
                if !patterns.contains_key(&(span.start, span.end)) {
                    report.errors.push(SemanticError {
                        code: "S06",
                        message: format!("cannot evaluate the constant `{name}` used as a pattern"),
                        span: *span,
                    });
                }
            }
        }
        return (Cow::Borrowed(program), report);
    }
    // Checks of a constant pattern itself (privacy, the value's type) run in
    // the first analysis only: the rewritten literal no longer names it.
    let pattern_errors: Vec<_> = report
        .errors
        .iter()
        .filter(|error| patterns.contains_key(&(error.span.start, error.span.end)))
        .cloned()
        .collect();
    let lengths = (!hidden.is_empty()).then_some(&lengths);
    let bindings = report.variant_bindings.clone();
    let operators: HashMap<(usize, usize), OperatorCall> = report
        .operator_calls
        .iter()
        .map(|(span, call)| ((span.start, span.end), call.clone()))
        .collect();
    let referents = report.referent_places.iter().map(|span| (span.start, span.end)).collect();
    let casts = report.identity_casts.iter().map(|span| (span.start, span.end)).collect();
    let program_with_values = rewritten(program, lengths, &patterns, &bindings, &operators, &referents, &casts);
    let mut report = analyze(&program_with_values);
    // Places whose type only the lengths gave (`(*q.first()).name` of a
    // `Q[[E; N]]`) are found in this analysis.
    let mut program_with_values = program_with_values;
    for _ in 0..2 {
        if report.referent_places.is_empty() && report.identity_casts.is_empty() {
            break;
        }
        let referents = report.referent_places.iter().map(|span| (span.start, span.end)).collect();
        let casts = report.identity_casts.iter().map(|span| (span.start, span.end)).collect();
        program_with_values =
            rewritten(&program_with_values, None, &no_patterns, &[], &HashMap::new(), &referents, &casts);
        report = analyze(&program_with_values);
    }
    report.errors.extend(pattern_errors);
    (Cow::Owned(program_with_values), report)
}
