// Quazi Programming Language
// Copyright (c) 2026 quazilang
// SPDX-License-Identifier: 0BSD

//! What a value of a type may hold or own, over everything that it consists
//! of. All these questions of the borrow checker share one walk, so that they
//! agree on what a type consists of (the payloads of `Result[T, E]` are its
//! type arguments, which no declaration says).

use super::*;

/// A walk over more types than this answers yes.
const TYPES_IN_A_WALK: usize = 1024;

/// A longer type name comes from a type that holds itself with ever larger
/// arguments: the walk answers yes.
const TYPE_NAME_IN_A_WALK: usize = 4096;

/// What a question says of one type of the walk.
enum Part {
    /// The answer is yes.
    Found,
    /// Nothing in this type matters.
    Nothing,
    /// This type decides in its place.
    Is(TypeKind),
    /// What a value of the type consists of decides.
    Components,
    /// Only the type arguments decide: a container of the library, whose
    /// fields are its own matter.
    Arguments,
}

/// What the exclusive references held by a value may keep.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum HeldTargets {
    /// No view: there are none, or they lead to numbers and owned texts.
    Nothing,
    /// Only `str` views.
    Texts,
    /// Any reference or view.
    Views,
}

/// What `type_may_contain_query` looks for in a type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TypeQuery {
    Views { storage: bool, owned_strings: bool },
    ReferenceSlot,
    /// An exclusive reference to a text variable (`&str!`).
    TextSlot,
    /// Views other than through exclusive references: `&T!` itself only
    /// carries its exclusive loan; what its referent holds still counts.
    SharedViews,
}

fn is_reference(ty: &TypeKind) -> bool {
    matches!(ty, TypeKind::Ref { .. } | TypeKind::MutRef { .. })
}

impl Analyzer {
    /// Whether `question` finds what it looks for in `ty` or in a type that a
    /// value of `ty` consists of. Unknown types answer yes. Each type is
    /// looked at once: another visit says nothing new, and following every
    /// path through types that hold each other takes exponential time (plan
    /// C20mg). The answer does not depend on the order of the visits.
    fn any_part_of_type(&self, ty: &TypeKind, question: impl Fn(&TypeKind) -> Part) -> bool {
        let mut pending = vec![ty.clone()];
        let mut seen = HashSet::new();
        while let Some(ty) = pending.pop() {
            let ty = self.resolve_type_aliases(&ty);
            let answer = question(&ty);
            match (answer, ty) {
                (Part::Found, _) => return true,
                (Part::Nothing, _) => {}
                (Part::Is(other), _) => pending.push(other),
                (Part::Arguments, TypeKind::Named { type_args, .. }) => {
                    pending.extend(type_args.into_iter().map(|argument| argument.node));
                }
                (Part::Components, ty @ TypeKind::Named { .. }) => {
                    let name = ty.to_string();
                    if name.len() > TYPE_NAME_IN_A_WALK || seen.len() >= TYPES_IN_A_WALK {
                        return true;
                    }
                    if !seen.insert(name) {
                        continue;
                    }
                    let Some(components) = self.component_types(&ty) else {
                        return true;
                    };
                    pending.extend(components);
                }
                (
                    Part::Components | Part::Arguments,
                    TypeKind::Array { elem_ty: inner, .. }
                    | TypeKind::Slice { elem_ty: inner }
                    | TypeKind::FlexibleArray { elem_ty: inner }
                    | TypeKind::Ref { inner }
                    | TypeKind::MutRef { inner }
                    | TypeKind::RawPtr { inner, .. },
                ) => pending.push(inner.node),
                (Part::Components | Part::Arguments, _) => return true,
            }
        }
        false
    }

    /// The types of the fields of a struct or of the payloads of an enum, and
    /// its type arguments (a parameter that no field uses may still say what
    /// a raw pointer reaches). `None`: an unknown type.
    fn component_types(&self, ty: &TypeKind) -> Option<Vec<TypeKind>> {
        let TypeKind::Named { name, type_args } = ty else {
            return None;
        };
        let declared: Vec<&TypeKind> = match self.struct_defs.get(name) {
            Some(fields) => fields.iter().map(|(_, ty)| ty).collect(),
            // The built-in `Option` and `Result` declare no payload types:
            // their payloads are their type arguments.
            None => self.enums.get(name)?.variant_fields.values().flatten().collect(),
        };
        let arguments = type_args.iter().map(|argument| argument.node.clone());
        let substitution: HashMap<String, TypeKind> = self
            .declared_type_parameters(name)
            .into_iter()
            .flatten()
            .cloned()
            .zip(arguments.clone())
            .collect();
        Some(
            declared
                .into_iter()
                .map(|field| super::typecheck::substitute_type_kind(field, &substitution))
                .chain(arguments)
                .collect(),
        )
    }

    /// `Array[T]` and the library's `Box[T]`: what they hold is `T`.
    fn is_library_container(&self, name: &str) -> bool {
        name == "Array"
            || name == "Box"
                && self
                    .resolve_symbol(name)
                    .is_some_and(|symbol| self.is_standard_library_span(symbol.span))
    }

    fn has_free_hook(&self, name: &str) -> bool {
        self.consuming_receiver_methods.contains(&format!("{name}.free"))
    }

    fn is_current_type_parameter(&self, name: &str) -> bool {
        self.current_generic_params.iter().flatten().any(|parameter| parameter == name)
    }

    /// Whether a value of `ty` may hold what `query` looks for, in any type
    /// that it reaches.
    pub(super) fn type_may_contain_query(&self, ty: &TypeKind, query: TypeQuery) -> bool {
        let (storage, owned_strings) = match query {
            TypeQuery::Views { storage, owned_strings } => (storage, owned_strings),
            TypeQuery::ReferenceSlot | TypeQuery::TextSlot | TypeQuery::SharedViews => (false, true),
        };
        self.any_part_of_type(ty, |ty| {
            if query == TypeQuery::SharedViews
                && let TypeKind::MutRef { inner } = ty
            {
                return Part::Is(inner.node.clone());
            }
            if owned_strings && self.is_checked_owned_string(ty) {
                return Part::Nothing;
            }
            if query == TypeQuery::TextSlot {
                match ty {
                    TypeKind::MutRef { inner } if matches!(self.resolve_type_aliases(&inner.node), TypeKind::Str) => {
                        return Part::Found;
                    }
                    TypeKind::Ref { inner }
                    | TypeKind::MutRef { inner }
                    | TypeKind::RawPtr { inner, .. }
                    | TypeKind::Slice { elem_ty: inner } => return Part::Is(inner.node.clone()),
                    TypeKind::Str => return Part::Nothing,
                    _ => {}
                }
            }
            if query == TypeQuery::ReferenceSlot {
                match ty {
                    // A slice points at its elements like a reference: a
                    // `[&&T]` holds reference variables' slots (review of
                    // plan C20g).
                    TypeKind::Ref { inner }
                    | TypeKind::MutRef { inner }
                    | TypeKind::RawPtr { inner, .. }
                    | TypeKind::Slice { elem_ty: inner } => {
                        let pointee = self.resolve_type_aliases(&inner.node);
                        return if is_reference(&pointee) { Part::Found } else { Part::Is(pointee) };
                    }
                    TypeKind::Str => return Part::Nothing,
                    _ => {}
                }
            }
            let found = match ty {
                TypeKind::RawPtr { .. } => storage,
                TypeKind::Str => !storage,
                TypeKind::Ref { inner } | TypeKind::MutRef { inner } => {
                    !storage || !matches!(inner.node, TypeKind::Str)
                }
                TypeKind::Dyn { .. } | TypeKind::Error => true,
                // A closure holds the views and references it captured
                // (D-038 item 1).
                TypeKind::Fn { .. } => !storage,
                // A slice borrows its elements' storage.
                TypeKind::Slice { .. } => true,
                TypeKind::Array { .. } | TypeKind::FlexibleArray { .. } => return Part::Components,
                // A generic parameter of the callable being analyzed may be
                // named like a declared type (`struct T` and `fn first[T](a:
                // T) T`): its instantiations are unknown (plan C20dq).
                TypeKind::Named { name, type_args } if type_args.is_empty() && self.is_current_type_parameter(name) => true,
                TypeKind::Named { .. } => return Part::Components,
                _ => false,
            };
            if found { Part::Found } else { Part::Nothing }
        })
    }

    /// Whether a value of `ty` may reach an exclusive reference (`&T!`)
    /// through its fields, elements or payloads; unknown types may.
    pub(super) fn bc_reaches_exclusive_reference(&self, ty: &TypeKind) -> bool {
        self.any_part_of_type(ty, |ty| match ty {
            TypeKind::MutRef { .. } => Part::Found,
            TypeKind::Ref { .. } | TypeKind::Str | TypeKind::Void => Part::Nothing,
            _ if control_flow::is_plain_scalar(ty) => Part::Nothing,
            TypeKind::Array { .. } | TypeKind::Slice { .. } => Part::Components,
            TypeKind::Named { name, .. } if name == "String" => Part::Nothing,
            TypeKind::Named { name, .. } if self.is_library_container(name) => Part::Arguments,
            TypeKind::Named { .. } => Part::Components,
            _ => Part::Found,
        })
    }

    /// What the exclusive references that a value of `ty` holds may keep
    /// (`P { out: &Array[str]!, src: str }`: texts). `opaque`: the type
    /// parameters whose values the code at hand cannot look into.
    pub(super) fn bc_held_exclusive_targets(&self, ty: &TypeKind, opaque: &[String]) -> HeldTargets {
        let holds = |matters: &dyn Fn(&TypeKind) -> bool| {
            self.any_part_of_type(ty, |ty| match ty {
                TypeKind::MutRef { inner } if matters(&inner.node) => Part::Found,
                // A `fn` value cannot store borrows through what it captured
                // (D-038 item 8). A `&H` leads to the references that `H`
                // holds (`*w.h.r = v` with `h: &H`, batch 25 review).
                TypeKind::Ref { .. } => Part::Components,
                TypeKind::MutRef { .. } | TypeKind::RawPtr { .. } | TypeKind::Fn { .. } => Part::Nothing,
                TypeKind::Str | TypeKind::Void => Part::Nothing,
                _ if control_flow::is_plain_scalar(ty) => Part::Nothing,
                TypeKind::Array { .. } | TypeKind::Slice { .. } => Part::Components,
                TypeKind::Named { name, .. } if name == "String" => Part::Nothing,
                TypeKind::Named { name, type_args } if type_args.is_empty() && opaque.contains(name) => Part::Nothing,
                TypeKind::Named { name, .. } if self.is_library_container(name) => Part::Arguments,
                TypeKind::Named { .. } => Part::Components,
                _ => Part::Found,
            })
        };
        if !holds(&|ty| self.bc_may_hold_borrowed_views(ty)) {
            HeldTargets::Nothing
        } else if holds(&|ty| self.bc_may_hold_borrowed_views(ty) && !self.bc_holds_only_text_views(ty)) {
            HeldTargets::Views
        } else {
            HeldTargets::Texts
        }
    }

    /// Whether a value of `ty` may own the bytes a `str` views. Views and
    /// references own nothing (what they reach is their origin); numbers
    /// (inline bytes), unknown types, trait objects, closures and types
    /// with a `free` hook may.
    pub(super) fn bc_may_own_text(&self, ty: &TypeKind) -> bool {
        self.any_part_of_type(ty, |ty| match ty {
            // Inline numbers are bytes an `unsafe` view may address
            // (`str_from_ptr(x.as_ptr())` of an `Array[u8]`, review of
            // C20bk): only views and references own nothing.
            TypeKind::Str | TypeKind::Ref { .. } | TypeKind::MutRef { .. } | TypeKind::Void => Part::Nothing,
            TypeKind::Array { .. } | TypeKind::Slice { .. } => Part::Components,
            TypeKind::Named { name, .. } if name == "String" => Part::Found,
            TypeKind::Named { name, .. } if name == "Array" => Part::Arguments,
            TypeKind::Named { name, .. } if self.has_free_hook(name) => Part::Found,
            TypeKind::Named { .. } => Part::Components,
            _ => Part::Found,
        })
    }

    /// Whether a text reached from a value of `ty` may lie in storage that
    /// the value owns or reaches through its exclusive references (`H { b:
    /// &String! }`: `h.b.push_str(..)` frees it). `H { r: &str!, v: str }`
    /// leads to no such storage: its texts lie where its views point.
    pub(super) fn bc_may_reach_text(&self, ty: &TypeKind) -> bool {
        self.any_part_of_type(ty, |ty| match ty {
            TypeKind::MutRef { .. } => Part::Components,
            TypeKind::Str => Part::Nothing,
            // The implementations are known in a closed program.
            TypeKind::Dyn { trait_name } => {
                if self.bc_implementations_reach_text(trait_name) { Part::Found } else { Part::Nothing }
            }
            TypeKind::RawPtr { .. } | TypeKind::Fn { .. } | TypeKind::CFn { .. } | TypeKind::Error => Part::Found,
            _ if self.bc_holds_text_bytes(ty) => Part::Found,
            TypeKind::Ref { .. } | TypeKind::Array { .. } | TypeKind::Slice { .. } | TypeKind::FlexibleArray { .. } => {
                Part::Components
            }
            TypeKind::Named { name, .. } if name == "String" => Part::Found,
            TypeKind::Named { name, .. } if name == "Array" && self.contiguous_element_contracts.contains_key(name) => {
                Part::Arguments
            }
            TypeKind::Named { name, .. } if self.has_free_hook(name) || self.is_current_type_parameter(name) => Part::Found,
            TypeKind::Named { .. } => Part::Components,
            _ => Part::Nothing,
        })
    }

    /// Whether a value of `ty` is a function that takes one of the type
    /// parameters `parameters`, or may hold or refer to one (`Fx[T]` with a
    /// field `f: fn(T) void`).
    pub(super) fn bc_leads_to_function_of(&self, ty: &TypeKind, parameters: &[String]) -> bool {
        self.any_part_of_type(ty, |ty| match ty {
            TypeKind::Fn { .. } | TypeKind::CFn { .. } => {
                if super::type_mentions_params(ty, parameters) { Part::Found } else { Part::Nothing }
            }
            TypeKind::Dyn { trait_name } if trait_name.contains('[') => Part::Found,
            TypeKind::Named { name, .. } if name == "Array" => Part::Arguments,
            TypeKind::Named { name, .. } if !self.struct_defs.contains_key(name) && !self.enums.contains_key(name) => Part::Nothing,
            TypeKind::Named { .. }
            | TypeKind::Ref { .. }
            | TypeKind::MutRef { .. }
            | TypeKind::RawPtr { .. }
            | TypeKind::Array { .. }
            | TypeKind::Slice { .. }
            | TypeKind::FlexibleArray { .. } => Part::Components,
            TypeKind::Error => Part::Found,
            _ => Part::Nothing,
        })
    }

    /// Whether `ty` stores numbers that a safe function may show as a text
    /// (`str_from_ptr(b.as_ptr())` of an `Array[u8]`, batch 25 review): a row
    /// of numbers, or a type that an `unsafe` body makes a text from.
    fn bc_holds_text_bytes(&self, ty: &TypeKind) -> bool {
        let number = |inner: &TypeKind| control_flow::is_plain_scalar(&self.resolve_type_aliases(inner));
        match ty {
            TypeKind::Array { elem_ty: inner, .. } | TypeKind::Slice { elem_ty: inner } | TypeKind::FlexibleArray { elem_ty: inner } => {
                number(&inner.node)
            }
            TypeKind::Named { name, type_args } => {
                name == "Array" && type_args.iter().any(|argument| number(&argument.node)) || self.text_made_from.contains(name)
            }
            _ => control_flow::is_plain_scalar(ty) && self.text_made_from.contains(&ty.to_string()),
        }
    }

    /// The types behind the references that a function with an `unsafe` body
    /// takes when its result may hold a text: the text may lie in the numbers
    /// of such a value (`fn view(self: &Small) str`). A type parameter stands
    /// for every number.
    pub(super) fn bc_collect_text_makers(&self) -> HashSet<String> {
        let mut found = HashSet::new();
        for (name, summary) in &self.ownership_signature_index {
            let known = summary.has_body && !self.unsafe_bodies.contains(name)
                || self.certified_effects.get(name).is_some_and(|record| record.is_complete());
            let Some(symbol) = self.resolve_symbol(name).filter(|_| !known) else {
                continue;
            };
            let declared = |name: &str| self.struct_defs.contains_key(name) || self.enums.contains_key(name);
            let makes_text = symbol.ty.as_ref().is_some_and(|ty| {
                self.any_part_of_type(ty, |ty| match ty {
                    TypeKind::Str => Part::Found,
                    TypeKind::Named { name, .. } if name == "String" || !declared(name) => Part::Nothing,
                    TypeKind::Named { name, .. } if name == "Array" => Part::Arguments,
                    TypeKind::Named { .. } | TypeKind::Ref { .. } | TypeKind::MutRef { .. } => Part::Components,
                    TypeKind::Array { .. } | TypeKind::Slice { .. } => Part::Components,
                    _ => Part::Nothing,
                })
            });
            if !makes_text {
                continue;
            }
            for parameter in &symbol.params {
                let (TypeKind::Ref { inner } | TypeKind::MutRef { inner }) = self.resolve_type_aliases(parameter) else {
                    continue;
                };
                match self.resolve_type_aliases(&inner.node) {
                    TypeKind::Named { name, .. } if declared(&name) => {
                        found.insert(name);
                    }
                    ty if control_flow::is_plain_scalar(&ty) => {
                        found.insert(ty.to_string());
                    }
                    TypeKind::Named { .. } | TypeKind::Dyn { .. } => found.extend(
                        ["i8", "i16", "i32", "i64", "u8", "u16", "u32", "u64", "isize", "usize", "f32", "f64"].map(str::to_string),
                    ),
                    _ => {}
                }
            }
        }
        found
    }

    /// `bc_may_reach_text` for a `dyn` value: unless every implementation is
    /// a plain struct or enum of numbers, texts and references to texts.
    fn bc_implementations_reach_text(&self, trait_name: &str) -> bool {
        if !self.certified_effects.is_empty() {
            return true;
        }
        let short = trait_name.rsplit('.').next().unwrap_or(trait_name);
        self.trait_impls
            .iter()
            .filter(|(_, traits)| traits.contains(trait_name) || traits.contains(short))
            .any(|(name, _)| {
                self.struct_generic_params.get(name).is_some_and(|params| !params.is_empty())
                    || self.any_part_of_type(&TypeKind::Named { name: name.clone(), type_args: Vec::new() }, |ty| match ty {
                        TypeKind::Str => Part::Nothing,
                        _ if self.bc_holds_text_bytes(ty) => Part::Found,
                        TypeKind::MutRef { .. } | TypeKind::Ref { .. } | TypeKind::Array { .. } => Part::Components,
                        TypeKind::Named { name, .. } if name == "String" || self.has_free_hook(name) => Part::Found,
                        TypeKind::Named { .. } => Part::Components,
                        _ if control_flow::is_plain_scalar(ty) => Part::Nothing,
                        _ => Part::Found,
                    })
            })
    }

    /// Whether a value of `ty` can retain no views but `str` ones (no
    /// references, slices, pointers, closures or unknown types): what a
    /// callee stores into it only views text bytes.
    pub(super) fn bc_holds_only_text_views(&self, ty: &TypeKind) -> bool {
        !self.any_part_of_type(ty, |ty| match ty {
            TypeKind::Str | TypeKind::Void => Part::Nothing,
            _ if control_flow::is_plain_scalar(ty) => Part::Nothing,
            TypeKind::Array { .. } => Part::Components,
            TypeKind::Named { name, .. } if name == "String" => Part::Nothing,
            TypeKind::Named { name, .. } if self.is_library_container(name) => Part::Arguments,
            TypeKind::Named { .. } => Part::Components,
            _ => Part::Found,
        })
    }

    /// Whether a value of `ty` may own storage that a `str` can view: a
    /// `String`, a raw pointer, a `free` hook other than a prelude contiguous
    /// container (whose elements are checked instead), a trait object, a
    /// closure, a generic parameter, or an unknown type. A struct holding
    /// both a `String` and a `str` (`S { buf: String, tag: str }`) can lend
    /// `s.buf.as_str()` under `Owner(s)`, so `String` returns true here.
    pub(super) fn bc_may_own_viewed_storage(&self, ty: &TypeKind) -> bool {
        self.any_part_of_type(ty, |ty| match ty {
            TypeKind::MutRef { .. } | TypeKind::RawPtr { .. } | TypeKind::Dyn { .. } | TypeKind::Fn { .. } => Part::Found,
            TypeKind::Ref { .. } | TypeKind::Array { .. } | TypeKind::Slice { .. } | TypeKind::FlexibleArray { .. } => {
                Part::Components
            }
            TypeKind::Named { name, .. } if name == "String" => Part::Found,
            TypeKind::Named { name, .. } if name == "Array" && self.contiguous_element_contracts.contains_key(name) => {
                Part::Arguments
            }
            TypeKind::Named { name, .. } if self.has_free_hook(name) || self.is_current_type_parameter(name) => Part::Found,
            TypeKind::Named { .. } => Part::Components,
            _ => Part::Nothing,
        })
    }
}
