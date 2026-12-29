// Quazi Programming Language
// Copyright (c) 2026 quazilang
// SPDX-License-Identifier: 0BSD

//! The type arguments of a generic struct literal (`P { a: 1 << n, b: x }`).
//!
//! The fields are checked in written order, each with the type that its
//! declaration gives, so the type arguments must be known before the first one
//! is checked. They are read off the forms of the values here, without
//! checking anything: what this cannot tell stays open, and the check of the
//! fields finds it.

use super::typecheck::{
    IntegerSource, infer_struct_type_subst, strip_expr_groups, substitute_type_kind, type_contains_error,
};
use super::*;

/// What the form of a value tells of its type.
enum Told {
    /// It takes the type of its place: `None`, `Array.new()`.
    Open,
    Type(ToldType),
    Unknown,
}

#[derive(Clone)]
struct ToldType {
    ty: TypeKind,
    /// Where the numbers in it come from.
    source: IntegerSource,
    /// The value has this very type. Otherwise a number of it may widen, and a
    /// value built in place (`Some(n)`) follows the type of its place.
    exact: bool,
}

impl Told {
    fn exact(ty: TypeKind) -> Self {
        Self::Type(ToldType { ty, source: IntegerSource::Value, exact: true })
    }

    fn number(ty: TypeKind, source: IntegerSource) -> Self {
        Self::Type(ToldType { ty, source, exact: false })
    }
}

/// What the values tell of each type parameter.
struct Evidence<'a> {
    params: &'a [String],
    told: HashMap<String, Vec<ToldType>>,
    /// Some value of these could not be read.
    unknown: HashSet<String>,
}

impl Evidence<'_> {
    fn unknown_in(&mut self, declared: &TypeKind) {
        for param in self.params {
            if type_mentions_params(declared, std::slice::from_ref(param)) {
                self.unknown.insert(param.clone());
            }
        }
    }
}

/// A call whose callee is declared: the types of its parameters and result,
/// the type parameters in them that the call leaves to inference, and the
/// arguments.
struct Callee<'e> {
    params: Vec<TypeKind>,
    result: TypeKind,
    binders: Vec<String>,
    args: Vec<&'e Expr>,
}

fn same(left: &TypeKind, right: &TypeKind) -> bool {
    left.to_string() == right.to_string()
}

fn named(name: &str, arguments: Vec<TypeKind>, span: Span) -> TypeKind {
    TypeKind::Named {
        name: name.to_string(),
        type_args: arguments.into_iter().map(|argument| Spanned::new(argument, span)).collect(),
    }
}

impl Analyzer {
    /// The types of those `params` that the field values determine, whatever
    /// order they are written in.
    pub(super) fn told_type_arguments(
        &self,
        params: &[String],
        fields: &[(&TypeKind, &Expr)],
    ) -> HashMap<String, TypeKind> {
        self.told_arguments(params, fields, &[]).into_iter().map(|(param, told)| (param, told.ty)).collect()
    }

    fn told_arguments(
        &self,
        params: &[String],
        fields: &[(&TypeKind, &Expr)],
        hidden: &[String],
    ) -> HashMap<String, ToldType> {
        let mut evidence = Evidence { params, told: HashMap::new(), unknown: HashSet::new() };
        for (declared, value) in fields {
            self.read_value(declared, value, hidden, &mut evidence);
        }
        let Evidence { told, unknown, .. } = evidence;
        told.into_iter()
            .filter(|(param, _)| !unknown.contains(param))
            .filter_map(|(param, told)| {
                let joined = told.into_iter().map(Some).reduce(|left, right| self.joined(left?, right?))??;
                Some((param, joined))
            })
            .collect()
    }

    /// Record what `value`, given for a part of the type `declared`, tells of
    /// the type parameters in it. The names in `hidden` are bound by patterns
    /// around it.
    fn read_value(&self, declared: &TypeKind, value: &Expr, hidden: &[String], evidence: &mut Evidence) {
        if !type_mentions_params(declared, evidence.params) {
            return;
        }
        let value = strip_expr_groups(value);
        if let ExprKind::Match { arms, .. } = &value.node {
            for arm in arms {
                let mut hidden = hidden.to_vec();
                hidden.extend(crate::parser::ast::pattern_all_bindings(&arm.pattern));
                self.read_value(declared, &arm.expr, &hidden, evidence);
            }
            return;
        }
        // The result of a generic call decides what its arguments are given
        // for: `id(1)` for a `T` says no more than `1`.
        if let Some(callee) = self.told_callee(value, hidden)
            && type_mentions_params(&callee.result, &callee.binders)
        {
            let mut bound = HashMap::new();
            infer_struct_type_subst(&callee.result, declared, &callee.binders, &mut bound);
            if bound.is_empty() {
                evidence.unknown_in(declared);
            }
            for (param, argument) in callee.params.iter().zip(callee.args) {
                self.read_value(&substitute_type_kind(param, &bound), argument, hidden, evidence);
            }
            return;
        }
        match (declared, &value.node) {
            (TypeKind::Named { name, type_args }, _) if type_args.is_empty() && evidence.params.contains(name) => {
                match self.told(value, hidden) {
                    Told::Open => {}
                    Told::Type(told) => evidence.told.entry(name.clone()).or_default().push(told),
                    Told::Unknown => {
                        evidence.unknown.insert(name.clone());
                    }
                }
                return;
            }
            (TypeKind::Named { name, type_args }, _)
                if let Some((variant, payload)) = self.sum_constructor(value)
                    && matches!((variant, name.as_str()), ("Some", "Option") | ("Ok" | "Err", "Result")) =>
            {
                if let Some(argument) = type_args.get(usize::from(variant == "Err")) {
                    self.read_value(&argument.node, payload, hidden, evidence);
                }
                return;
            }
            (TypeKind::Array { elem_ty, .. }, ExprKind::ArrayLit(elements)) => {
                for element in elements {
                    self.read_value(&elem_ty.node, element, hidden, evidence);
                }
                return;
            }
            (TypeKind::Fn { return_ty, .. }, ExprKind::Closure { params, body, .. }) => {
                if params.is_empty() {
                    self.read_value(&return_ty.node, body, hidden, evidence);
                }
                return;
            }
            (TypeKind::Named { name, type_args }, ExprKind::StructInit { name: written, fields })
                if self.struct_name(written) == *name =>
            {
                let params = self.struct_generic_params.get(name).cloned().unwrap_or_default();
                let arguments: HashMap<String, TypeKind> =
                    params.into_iter().zip(type_args.iter().map(|argument| argument.node.clone())).collect();
                for (field, value) in fields {
                    if let Some((_, ty)) = self.struct_defs.get(name).and_then(|declared| declared.iter().find(|(declared, _)| declared == field)) {
                        self.read_value(&substitute_type_kind(ty, &arguments), value, hidden, evidence);
                    }
                }
                return;
            }
            _ => {}
        }
        match self.told(value, hidden) {
            Told::Open => {}
            Told::Unknown => evidence.unknown_in(declared),
            Told::Type(told) => {
                let mut bound = HashMap::new();
                infer_struct_type_subst(declared, &told.ty, evidence.params, &mut bound);
                for param in evidence.params {
                    match bound.remove(param) {
                        Some(ty) => {
                            evidence.told.entry(param.clone()).or_default().push(ToldType { ty, source: IntegerSource::Value, exact: true });
                        }
                        None if type_mentions_params(declared, std::slice::from_ref(param)) => {
                            evidence.unknown.insert(param.clone());
                        }
                        None => {}
                    }
                }
            }
        }
    }

    /// The type that holds the values of both, or None.
    fn joined(&self, left: ToldType, right: ToldType) -> Option<ToldType> {
        let exact = left.exact || right.exact;
        let source = left.source.max(right.source);
        let ty = if same(&left.ty, &right.ty) {
            left.ty
        } else if Self::is_integer(&left.ty) && Self::is_integer(&right.ty) {
            self.joined_integer_type((&left.ty, left.source), (&right.ty, right.source))
                .filter(|ty| (!left.exact || same(ty, &left.ty)) && (!right.exact || same(ty, &right.ty)))?
        } else if Self::is_float(&left.ty) || Self::is_float(&right.ty) {
            // A number literal takes the float type beside it, and `f32`
            // widens to `f64`.
            let follows = |number: &ToldType, other: &ToldType| {
                !number.exact
                    && Self::is_float(&other.ty)
                    && (number.source == IntegerSource::Literal && (Self::is_integer(&number.ty) || Self::is_float(&number.ty))
                        || self.number_widens(&number.ty, &other.ty) && Self::is_float(&number.ty))
            };
            match (follows(&left, &right), follows(&right, &left)) {
                // Of two literals, or a literal and a value, the value decides.
                (true, true) if left.source == IntegerSource::Value => left.ty,
                (true, true) if Self::is_integer(&right.ty) => left.ty,
                (true, _) => right.ty,
                (_, true) => left.ty,
                _ => return None,
            }
        } else {
            return self.joined_parts(left, right, exact, source);
        };
        Some(ToldType { ty, source, exact })
    }

    /// `joined` of two values of one generic type or two lists.
    fn joined_parts(&self, left: ToldType, right: ToldType, exact: bool, source: IntegerSource) -> Option<ToldType> {
        let part = |told: &ToldType, ty: &Type| ToldType { ty: ty.node.clone(), source: told.source, exact: told.exact };
        let ty = match (&left.ty, &right.ty) {
            (TypeKind::Named { name, type_args }, TypeKind::Named { name: other, type_args: others })
                if name == other && type_args.len() == others.len() =>
            {
                let arguments: Option<Vec<Type>> = type_args
                    .iter()
                    .zip(others)
                    .map(|(argument, other)| {
                        let joined = self.joined(part(&left, argument), part(&right, other))?;
                        Some(Spanned::new(joined.ty, argument.span))
                    })
                    .collect();
                TypeKind::Named { name: name.clone(), type_args: arguments? }
            }
            (TypeKind::Array { elem_ty, len }, TypeKind::Array { elem_ty: other, len: other_len }) if len == other_len => {
                let joined = self.joined(part(&left, elem_ty), part(&right, other))?;
                TypeKind::Array { elem_ty: Box::new(Spanned::new(joined.ty, elem_ty.span)), len: *len }
            }
            _ => return None,
        };
        Some(ToldType { ty, source, exact })
    }

    /// The type of `value`, as far as its form and the declarations tell it.
    fn told(&self, value: &Expr, hidden: &[String]) -> Told {
        let value = strip_expr_groups(value);
        if let Some(constant) = crate::evaluation::literal_operand_value(value) {
            return Self::literal_integer_type(constant).map_or(Told::Unknown, |ty| Told::number(ty, IntegerSource::Literal));
        }
        let of = |ty: Option<TypeKind>| match ty.map(|ty| self.resolve_type_aliases(&ty)) {
            Some(TypeKind::Never) => Told::Open,
            Some(ty) if type_contains_error(&ty) || matches!(ty, TypeKind::Void) => Told::Unknown,
            Some(ty) if Self::is_integer(&ty) || Self::is_float(&ty) => Told::number(ty, IntegerSource::Value),
            Some(ty) => Told::exact(ty),
            None => Told::Unknown,
        };
        match &value.node {
            ExprKind::Literal(Literal::Float(_)) => Told::number(TypeKind::Float64, IntegerSource::Literal),
            ExprKind::Literal(Literal::Bool(_)) => Told::exact(TypeKind::Bool),
            ExprKind::Ident(name) if hidden.contains(name) => Told::Unknown,
            ExprKind::Ident(name) if name == "None" && !self.is_local_binding(name) => Told::Open,
            ExprKind::Ident(name) => of(self
                .resolve_symbol(name)
                .filter(|symbol| matches!(symbol.kind, SymbolKind::Variable { .. } | SymbolKind::Parameter) && !symbol.is_import && !symbol.variadic)
                .and_then(|symbol| symbol.ty)),
            ExprKind::Cast { ty, .. } => of(Some(ty.node.clone())),
            ExprKind::Unary { op: UnaryOpKind::Neg, expr } => match self.told(expr, hidden) {
                Told::Type(told) if Self::is_integer(&told.ty) || Self::is_float(&told.ty) => Told::Type(told),
                _ => Told::Unknown,
            },
            ExprKind::Unary { op: UnaryOpKind::Deref, expr } => match self.told(expr, hidden) {
                Told::Type(ToldType { ty: TypeKind::Ref { inner } | TypeKind::MutRef { inner }, .. }) => of(Some(inner.node)),
                _ => Told::Unknown,
            },
            ExprKind::Unary { op: op @ (UnaryOpKind::Ref | UnaryOpKind::RefMut), expr } => match self.told(expr, hidden) {
                Told::Type(told) if told.source == IntegerSource::Value => {
                    let inner = Box::new(Spanned::new(told.ty, expr.span));
                    Told::exact(if matches!(op, UnaryOpKind::Ref) { TypeKind::Ref { inner } } else { TypeKind::MutRef { inner } })
                }
                _ => Told::Unknown,
            },
            ExprKind::Binary { left, op, right } => self.told_operation(left, op, right, hidden),
            ExprKind::Assign { target, .. } => self.told(target, hidden),
            ExprKind::Field { object, name } => {
                if name == "None" && matches!(&object.node, ExprKind::Ident(owner) if owner == "Option" && !self.is_local_binding(owner)) {
                    return Told::Open;
                }
                let Some(TypeKind::Named { name: owner, type_args }) = self.told_place(object, hidden) else {
                    return Told::Unknown;
                };
                let params = self.struct_generic_params.get(&owner).cloned().unwrap_or_default();
                let arguments = params.into_iter().zip(type_args.into_iter().map(|argument| argument.node)).collect();
                of(self
                    .struct_defs
                    .get(&owner)
                    .and_then(|fields| fields.iter().find(|(field, _)| field == name))
                    .map(|(_, ty)| substitute_type_kind(ty, &arguments)))
            }
            ExprKind::Index { object, .. } => match self.told_place(object, hidden) {
                Some(TypeKind::Array { elem_ty, .. }) => of(Some(elem_ty.node)),
                _ => Told::Unknown,
            },
            ExprKind::Try { expr } => match self.told(expr, hidden) {
                Told::Type(ToldType { ty: TypeKind::Named { name, type_args }, .. }) if matches!(name.as_str(), "Option" | "Result") => {
                    of(type_args.into_iter().next().map(|argument| argument.node))
                }
                _ => Told::Unknown,
            },
            ExprKind::ArrayLit(elements) => match self.told_together(elements.iter().map(|element| (element, hidden.to_vec()))) {
                Told::Type(told) => Told::Type(ToldType {
                    ty: TypeKind::Array { elem_ty: Box::new(Spanned::new(told.ty, value.span)), len: elements.len() as u64 },
                    source: told.source,
                    exact: false,
                }),
                other => other,
            },
            ExprKind::Match { arms, .. } => self.told_together(arms.iter().map(|arm| {
                let mut hidden = hidden.to_vec();
                hidden.extend(crate::parser::ast::pattern_all_bindings(&arm.pattern));
                (&arm.expr, hidden)
            })),
            ExprKind::StructInit { name, fields } => {
                let name = self.struct_name(name);
                let Some(declared) = self.struct_defs.get(&name) else {
                    return Told::Unknown;
                };
                let params = self.struct_generic_params.get(&name).cloned().unwrap_or_default();
                if params.is_empty() {
                    return Told::exact(named(&name, Vec::new(), value.span));
                }
                let values: Vec<(&TypeKind, &Expr)> = fields
                    .iter()
                    .filter_map(|(field, value)| Some((&declared.iter().find(|(declared, _)| declared == field)?.1, value)))
                    .collect();
                let mut told = self.told_arguments(&params, &values, hidden);
                let arguments: Option<Vec<ToldType>> = params.iter().map(|param| told.remove(param)).collect();
                self.told_built(&name, arguments, value.span)
            }
            ExprKind::Call { .. } | ExprKind::MethodCall { .. } => {
                if let Some((variant, payload)) = self.sum_constructor(value) {
                    return match (variant, self.told(payload, hidden)) {
                        ("Some", Told::Type(told)) => self.told_built("Option", Some(vec![told]), value.span),
                        _ => Told::Unknown,
                    };
                }
                let Some(callee) = self.told_callee(value, hidden) else {
                    return Told::Unknown;
                };
                if !type_mentions_params(&callee.result, &callee.binders) {
                    return of(Some(callee.result));
                }
                if callee.args.is_empty() {
                    return Told::Open;
                }
                let values: Vec<(&TypeKind, &Expr)> = callee.params.iter().zip(callee.args).collect();
                let told = self.told_arguments(&callee.binders, &values, hidden);
                let source = told.values().map(|told| told.source).min().unwrap_or(IntegerSource::Value);
                let bound = told.into_iter().map(|(param, told)| (param, told.ty)).collect();
                let result = substitute_type_kind(&callee.result, &bound);
                if type_mentions_params(&result, &callee.binders) {
                    return Told::Unknown;
                }
                match of(Some(result)) {
                    Told::Type(told) => Told::Type(ToldType { source, exact: false, ..told }),
                    other => other,
                }
            }
            _ => Told::Unknown,
        }
    }

    /// A value of the generic type `name` built in place.
    fn told_built(&self, name: &str, arguments: Option<Vec<ToldType>>, span: Span) -> Told {
        let Some(arguments) = arguments else {
            return Told::Unknown;
        };
        let source = arguments.iter().map(|argument| argument.source).max().unwrap_or(IntegerSource::Value);
        let exact = arguments.iter().any(|argument| argument.exact);
        Told::Type(ToldType { ty: named(name, arguments.into_iter().map(|argument| argument.ty).collect(), span), source, exact })
    }

    /// What the elements of a list or the arms of a choice tell together.
    fn told_together<'e>(&self, values: impl Iterator<Item = (&'e Expr, Vec<String>)>) -> Told {
        let mut together: Option<ToldType> = None;
        for (value, hidden) in values {
            match (self.told(value, &hidden), together.take()) {
                (Told::Unknown, _) => return Told::Unknown,
                (Told::Open, earlier) => together = earlier,
                (Told::Type(told), None) => together = Some(told),
                (Told::Type(told), Some(earlier)) => match self.joined(earlier, told) {
                    Some(joined) => together = Some(joined),
                    None => return Told::Unknown,
                },
            }
        }
        together.map_or(Told::Open, Told::Type)
    }

    fn told_operation(&self, left: &Expr, op: &BinOpKind, right: &Expr, hidden: &[String]) -> Told {
        let computed = |told: ToldType| {
            let source = if told.source == IntegerSource::Value { IntegerSource::Value } else { IntegerSource::Computed };
            Told::number(told.ty, source)
        };
        match op {
            BinOpKind::Shl | BinOpKind::Shr => match self.told(left, hidden) {
                Told::Type(told) if Self::is_integer(&told.ty) => computed(told),
                _ => Told::Unknown,
            },
            BinOpKind::Add
            | BinOpKind::Sub
            | BinOpKind::Mul
            | BinOpKind::Div
            | BinOpKind::Mod
            | BinOpKind::BitAnd
            | BinOpKind::BitOr
            | BinOpKind::BitXor => match (self.told(left, hidden), self.told(right, hidden)) {
                (Told::Type(left), Told::Type(right))
                    if [&left.ty, &right.ty].into_iter().all(|ty| Self::is_integer(ty) || Self::is_float(ty)) =>
                {
                    // The type of `f32 + f64` follows its left operand.
                    let mixes = Self::is_float(&left.ty) && Self::is_float(&right.ty) && !same(&left.ty, &right.ty);
                    match self.joined(left, right) {
                        Some(told) if !mixes && Self::is_float(&told.ty) => Told::Type(told),
                        Some(told) if !mixes => computed(told),
                        _ => Told::Unknown,
                    }
                }
                _ => Told::Unknown,
            },
            BinOpKind::EqEq
            | BinOpKind::NotEq
            | BinOpKind::Lt
            | BinOpKind::Gt
            | BinOpKind::LtEq
            | BinOpKind::GtEq
            | BinOpKind::AndAnd
            | BinOpKind::OrOr => Told::exact(TypeKind::Bool),
            _ => Told::Unknown,
        }
    }

    /// The type of the value that `place` reaches, through a reference too.
    fn told_place(&self, place: &Expr, hidden: &[String]) -> Option<TypeKind> {
        match self.told(place, hidden) {
            Told::Type(told) if told.source == IntegerSource::Value => Some(match told.ty {
                TypeKind::Ref { inner } | TypeKind::MutRef { inner } => self.resolve_type_aliases(&inner.node),
                ty => ty,
            }),
            _ => None,
        }
    }

    /// `Some(x)`, `Ok(x)`, `Err(x)`, also `Option.Some(x)`.
    fn sum_constructor<'e>(&self, value: &'e Expr) -> Option<(&'e str, &'e Expr)> {
        let (variant, args) = match &value.node {
            ExprKind::Call { callee, args, named_args, .. } if named_args.is_empty() => match &callee.node {
                ExprKind::Ident(name) if !self.is_local_binding(name) => (name, args),
                _ => return None,
            },
            ExprKind::MethodCall { object, method, args, named_args, .. } if named_args.is_empty() => match &object.node {
                ExprKind::Ident(owner) if matches!(owner.as_str(), "Option" | "Result") && !self.is_local_binding(owner) => (method, args),
                _ => return None,
            },
            _ => return None,
        };
        match args.as_slice() {
            [payload] if matches!(variant.as_str(), "Some" | "Ok" | "Err") => Some((variant, payload)),
            _ => None,
        }
    }

    fn struct_name(&self, written: &str) -> String {
        self.type_name_bindings.get(written).map_or_else(|| written.to_string(), |binding| binding.name.clone())
    }

    /// The declared callee of a call, when its name alone tells it.
    fn told_callee<'e>(&self, call: &'e Expr, hidden: &[String]) -> Option<Callee<'e>> {
        let (name, type_args, args, receiver) = match &call.node {
            ExprKind::Call { callee, type_args, args, named_args } if named_args.is_empty() => {
                let ExprKind::Ident(name) = &callee.node else {
                    return None;
                };
                (Some(name).filter(|name| !hidden.contains(name)).and_then(|name| self.resolve_bare_fn_name(name))?, type_args, args, None)
            }
            ExprKind::MethodCall { object, method, type_args, args, named_args } if named_args.is_empty() => {
                if let Some(owner) = self.constructed_receiver_type(call).filter(|owner| !hidden.iter().any(|name| name == owner)) {
                    (format!("{owner}.{method}"), type_args, args, None)
                } else {
                    let receiver = self.told_place(object, hidden)?;
                    let owner = match &receiver {
                        TypeKind::Named { name, .. } => name.clone(),
                        other => other.to_string(),
                    };
                    (format!("{owner}.{method}"), type_args, args, Some(receiver))
                }
            }
            _ => return None,
        };
        let symbol = self.resolve_symbol(&name)?;
        if symbol.kind != SymbolKind::Function || symbol.variadic || super::typecheck::dispatches_on_arguments(&symbol) {
            return None;
        }
        let mut binders = self.generic_params_for_function(&name);
        let mut bound = HashMap::new();
        let mut params = symbol.params.as_slice();
        if let Some(receiver) = receiver {
            let (first, rest) = params.split_first()?;
            let declared = match first {
                TypeKind::Ref { inner } | TypeKind::MutRef { inner } => &inner.node,
                other => other,
            };
            infer_struct_type_subst(declared, &receiver, &binders, &mut bound);
            params = rest;
        }
        if !type_args.is_empty() {
            let open: Vec<String> = binders.iter().filter(|binder| !bound.contains_key(*binder)).cloned().collect();
            if open.len() != type_args.len() {
                return None;
            }
            bound.extend(open.into_iter().zip(type_args.iter().map(|argument| argument.node.clone())));
        }
        binders.retain(|binder| !bound.contains_key(binder));
        let result = substitute_type_kind(symbol.ty.as_ref()?, &bound);
        if params.len() != args.len() || super::typecheck::type_mentions_self(&result) {
            return None;
        }
        Some(Callee {
            params: params.iter().map(|param| substitute_type_kind(param, &bound)).collect(),
            result,
            binders,
            args: args.iter().collect(),
        })
    }
}
