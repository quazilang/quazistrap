// Quazi Programming Language
// Copyright (c) 2026 quazilang
// SPDX-License-Identifier: 0BSD

//! Value conversions of generic bodies, checked per specialization. A
//! template accepts any type where a type parameter is involved (`lend(v)` of
//! `v: T`, `Some(y * 2.0)` for `Option[T]`, `o as Option[T]`), and code
//! generation emits no conversion for it, so each concrete specialization
//! must give both sides the same representation (plans C20ez, C20gp).

use super::typecheck::{substitute_type_kind, type_contains_error};
use super::*;

const MAX_SITES: usize = 262_144;
const MAX_WORK: usize = 4_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum ValueUse {
    /// The value is stored, passed or returned where the type is expected.
    Convert,
    /// A float literal, which takes any float type.
    FloatLiteral,
    /// The value is written `value as Type`.
    Cast,
    /// `c[value]` of a 64-bit integer index, which takes any integer.
    Index,
}

#[derive(Debug)]
struct Site {
    span: Span,
    usage: ValueUse,
    expected: TypeKind,
    actual: TypeKind,
}

#[derive(Default)]
pub(super) struct ValueFacts {
    by_callable: HashMap<String, Vec<Site>>,
    seen: HashSet<(usize, usize, ValueUse, String, String)>,
    exhausted: bool,
}

impl ValueFacts {
    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }
}

/// Whether `ty` is `str` below shared references only.
fn is_shared_view(ty: &TypeKind) -> bool {
    match ty {
        TypeKind::Str => true,
        TypeKind::Ref { inner } => is_shared_view(&inner.node),
        _ => false,
    }
}

impl Analyzer {
    fn mentions_scoped_parameter(&self, ty: &TypeKind) -> bool {
        match ty {
            TypeKind::Named { name, type_args } => {
                (type_args.is_empty()
                    && self
                        .current_generic_params
                        .iter()
                        .any(|scope| scope.contains(name)))
                    || type_args
                        .iter()
                        .any(|argument| self.mentions_scoped_parameter(&argument.node))
            }
            TypeKind::Ref { inner } | TypeKind::MutRef { inner } | TypeKind::RawPtr { inner, .. } => {
                self.mentions_scoped_parameter(&inner.node)
            }
            TypeKind::Array { elem_ty, .. }
            | TypeKind::Slice { elem_ty }
            | TypeKind::FlexibleArray { elem_ty } => self.mentions_scoped_parameter(&elem_ty.node),
            TypeKind::Fn { params, return_ty } | TypeKind::CFn { params, return_ty } => {
                params
                    .iter()
                    .any(|parameter| self.mentions_scoped_parameter(&parameter.node))
                    || self.mentions_scoped_parameter(&return_ty.node)
            }
            _ => false,
        }
    }

    /// Defers a use of an `actual` value as `expected`, which the template
    /// accepted, to every specialization of the current generic body.
    pub(super) fn defer_value_use(&mut self, span: Span, usage: ValueUse, expected: &TypeKind, actual: &TypeKind) {
        if self.current_generic_params.iter().all(Vec::is_empty) {
            return;
        }
        let expected = self.resolve_type_aliases(expected);
        let actual = self.resolve_type_aliases(actual);
        if !self.mentions_scoped_parameter(&expected) && !self.mentions_scoped_parameter(&actual) {
            return;
        }
        if type_contains_error(&expected) || type_contains_error(&actual) {
            return;
        }
        let (expected_text, actual_text) = (expected.to_string(), actual.to_string());
        if expected_text == actual_text {
            return;
        }
        let Some(callable) = self.current_function.last().cloned() else {
            return;
        };
        if self.values.exhausted
            || !self
                .values
                .seen
                .insert((span.start, span.end, usage, expected_text, actual_text))
        {
            return;
        }
        if self.values.seen.len() > MAX_SITES {
            self.values.exhausted = true;
            self.push_error(span, "S14", "generic value source-fact budget exceeded".into());
            return;
        }
        self.values.by_callable.entry(callable).or_default().push(Site {
            span,
            usage,
            expected,
            actual,
        });
    }

    /// Whether a concrete `actual` value is stored as `expected` unchanged,
    /// by the conversions a non-generic body performs without the value's
    /// expression.
    fn specialized_value_fits(&self, expected: &TypeKind, actual: &TypeKind) -> bool {
        // Every shared level of a `str` chain is the view itself (D-030).
        if is_shared_view(expected) && is_shared_view(actual) {
            return true;
        }
        match (expected, actual) {
            (_, TypeKind::Never) => true,
            (TypeKind::Dyn { trait_name }, actual) if !matches!(actual, TypeKind::Dyn { .. }) => {
                self.converts_to_dyn(trait_name, actual)
            }
            (TypeKind::Ref { inner: expected_inner }, TypeKind::Ref { inner: actual_inner })
                if let TypeKind::Dyn { trait_name } = self.resolve_type_aliases(&expected_inner.node)
                    && !matches!(self.resolve_type_aliases(&actual_inner.node), TypeKind::Dyn { .. }) =>
            {
                self.converts_to_dyn(&trait_name, &self.resolve_type_aliases(&actual_inner.node))
            }
            (TypeKind::Ref { inner: expected }, TypeKind::MutRef { inner: actual }) => {
                self.types_have_same_exact_runtime_shape(&expected.node, &actual.node)
            }
            (expected, actual) if Self::is_integer(expected) && Self::is_integer(actual) => {
                Self::integer_widens(actual, expected)
            }
            (TypeKind::Float64, actual) if Self::is_float(actual) => true,
            (TypeKind::RawPtr { .. }, TypeKind::RawPtr { .. })
            | (TypeKind::Fn { .. }, TypeKind::Fn { .. })
            | (TypeKind::CFn { .. }, TypeKind::CFn { .. }) => self.types_compatible(expected, actual),
            _ => self.types_have_same_exact_runtime_shape(expected, actual),
        }
    }

    pub(super) fn validate_value_specializations(
        &mut self,
        concrete: &BTreeSet<OwnershipCallableId>,
        checkpoint: &mut impl FnMut() -> Result<(), crate::cancel::Cancelled>,
    ) -> Result<(), crate::cancel::Cancelled> {
        if self.values.by_callable.is_empty() {
            return Ok(());
        }
        let mut work = MAX_WORK;
        let mut checked = BTreeSet::new();
        let mut rejected: HashSet<(usize, usize)> =
            self.errors.iter().map(|error| (error.span.start, error.span.end)).collect();
        let mut diagnostics = Vec::new();
        'specializations: for mono in &self.monomorphizations {
            checkpoint()?;
            let Some(sites) = self.values.by_callable.get(&mono.fn_name) else {
                continue;
            };
            let id = self.ownership_callable_id(&mono.fn_name, &mono.type_args);
            if !concrete.contains(&id) || !checked.insert(id) {
                continue;
            }
            let Some(substitution) =
                self.bc_specialization_substitution(mono, self.method_impl_targets.get(&mono.fn_name))
            else {
                diagnostics.push(SemanticError {
                    span: sites[0].span,
                    code: "S14",
                    message: format!(
                        "internal: cannot check specialization `{}` (its type arguments do not match the declaration's parameters)",
                        mono.mangled_name
                    ),
                });
                continue;
            };
            for site in sites {
                checkpoint()?;
                if work == 0 {
                    diagnostics.push(SemanticError {
                        span: site.span,
                        code: "S14",
                        message: "generic value specialization work budget exceeded".into(),
                    });
                    break 'specializations;
                }
                work -= 1;
                let expected = self.resolve_type_aliases(&substitute_type_kind(&site.expected, &substitution));
                let actual = self.resolve_type_aliases(&substitute_type_kind(&site.actual, &substitution));
                let (fits, code, message) = match site.usage {
                    ValueUse::Convert => (
                        self.specialized_value_fits(&expected, &actual),
                        "S01",
                        format!("expected `{expected}`, got `{actual}`"),
                    ),
                    ValueUse::FloatLiteral => (
                        Self::is_float(&expected) && Self::is_float(&actual),
                        "S01",
                        format!("expected `{expected}`, got a float literal"),
                    ),
                    ValueUse::Cast => (
                        self.cast_is_allowed(&actual, &expected),
                        "S06",
                        format!("invalid cast from {actual} to {expected}"),
                    ),
                    ValueUse::Index => (
                        Self::is_integer(&actual) || self.specialized_value_fits(&expected, &actual),
                        "S01",
                        format!("expected `{expected}`, got `{actual}`"),
                    ),
                };
                if !fits && rejected.insert((site.span.start, site.span.end)) {
                    diagnostics.push(SemanticError {
                        span: site.span,
                        code,
                        message: format!(
                            "specialization `{}`: {message} (`{}` and `{}` in the generic body)",
                            mono.mangled_name, site.expected, site.actual
                        ),
                    });
                }
            }
        }
        self.errors.extend(diagnostics);
        Ok(())
    }
}
