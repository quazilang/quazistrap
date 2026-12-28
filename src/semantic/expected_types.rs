// Quazi Programming Language
// Copyright (c) 2026 quazilang
// SPDX-License-Identifier: 0BSD

//! The types that the surrounding expressions expect of the one being typed.
use crate::parser::ast::TypeKind;

static NOTHING: TypeKind = TypeKind::Void;

enum Expected {
    /// The type of the whole expression. `Void` says that nothing is known
    /// and that the expressions around say nothing either.
    Type(TypeKind),
    /// The expression is a part (a receiver, an operand, an object, an
    /// argument) of the one a type is expected of. `beside_others`: one of
    /// several arguments.
    Part { beside_others: bool },
}

/// Expected types, innermost last.
#[derive(Default)]
pub(super) struct ExpectedTypes {
    stack: Vec<Expected>,
}

impl ExpectedTypes {
    pub(super) fn push(&mut self, ty: TypeKind) {
        self.stack.push(Expected::Type(ty));
    }

    /// Enter a part of an expression: `context` is the type expected of the
    /// part itself, when the whole says it.
    pub(super) fn push_part(&mut self, context: Option<TypeKind>, beside_others: bool) {
        self.stack.push(context.map_or(Expected::Part { beside_others }, Expected::Type));
    }

    pub(super) fn pop(&mut self) {
        self.stack.pop();
    }

    pub(super) fn clear(&mut self) {
        self.stack.clear();
    }

    /// The type expected of this very expression, `Void` when unknown.
    pub(super) fn last(&self) -> Option<&TypeKind> {
        self.stack.last().map(|expected| match expected {
            Expected::Type(ty) => ty,
            Expected::Part { .. } => &NOTHING,
        })
    }

    /// The type expected of this expression or of the nearest one it is a
    /// part of. It is a guess for what nothing else determines: the `T` of
    /// `Bag.new()` in `const b: Bag[i64] = id(Bag.new()).tagged(4)`.
    pub(super) fn nearest(&self) -> Option<&TypeKind> {
        self.nearest_through(|_| true)
    }

    /// `nearest`, but not for one of several arguments: another argument of
    /// the call may still tell its type.
    pub(super) fn nearest_if_alone(&self) -> Option<&TypeKind> {
        self.nearest_through(|beside_others| !beside_others)
    }

    fn nearest_through(&self, passes: impl Fn(bool) -> bool) -> Option<&TypeKind> {
        for expected in self.stack.iter().rev() {
            match expected {
                Expected::Type(TypeKind::Void) => return None,
                Expected::Type(ty) => return Some(ty),
                Expected::Part { beside_others } if !passes(*beside_others) => return None,
                Expected::Part { .. } => {}
            }
        }
        None
    }
}
