// Quazi Programming Language
// Copyright (c) 2026 quazilang
// SPDX-License-Identifier: 0BSD

//! Compile-time evaluation of `const` initializers (D-032).
//!
//! The evaluator interprets type-checked source: every expression's type and
//! resolved callee come from the semantic annotations, so integer widths,
//! literal types and overloads are exactly those the program uses. It models
//! only operations without effects (scalar and `str` values, locals, control
//! flow, calls of non-generic source functions with bodies). Anything else
//! (I/O, raw pointers, `unsafe`, globals other than constants, heap values,
//! intrinsics and foreign functions) makes the value unknown, with a reason.
//!
//! Results must equal what the program computes at run time, so the rules
//! follow the runtime: checked `+ - * / %`, unary `-` and `**` (D-022,
//! D-016) fail where the program panics; shifts keep the low bits of their
//! type; `as` between integers truncates (D-021); floating-point operations
//! use the same IEEE operations. Operations whose runtime result the
//! evaluator does not reproduce exactly (shift counts outside the type,
//! float/integer casts, float powers) are not evaluated.

use std::collections::HashMap;

use crate::parser::ast::{
    BinOpKind, Block, CompoundAssignOp, Expr, ExprKind, ForIter, ForLoop, IncDecOp, Item, ItemKind,
    Literal, LiteralValue, MatchArm, PatternKind, Span, Stmt, StmtKind, TypeKind, UnaryOpKind,
};

use super::types::{ConstValue, ExprAnnotation};

/// Interpreter steps (expressions and statements) one evaluation may take.
pub(crate) const STEP_LIMIT: u64 = 1_000_000;
/// Nested source calls one evaluation may make.
pub(crate) const DEPTH_LIMIT: usize = 128;
/// Bytes of `str` text one evaluation may create.
pub(crate) const MEMORY_LIMIT: usize = 1 << 20;

/// Why a value is not known at compile time.
#[derive(Debug, Clone)]
pub(crate) struct NotConstant {
    pub span: Span,
    pub reason: String,
}

type Eval<T> = Result<T, NotConstant>;

fn fail<T>(span: Span, reason: impl Into<String>) -> Eval<T> {
    Err(NotConstant {
        span,
        reason: reason.into(),
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct IntKind {
    bits: u32,
    signed: bool,
}

impl IntKind {
    /// An integer literal (or a folded constant) before it takes the type of
    /// its context (D-022): exact, and converted on use.
    const UNTYPED: Self = Self { bits: 128, signed: true };

    fn is_untyped(self) -> bool {
        self == Self::UNTYPED
    }

    fn of(ty: &TypeKind) -> Option<Self> {
        let (bits, signed) = match ty {
            TypeKind::Int8 => (8, true),
            TypeKind::Int16 => (16, true),
            TypeKind::Int32 => (32, true),
            TypeKind::Int64 | TypeKind::Isize => (64, true),
            TypeKind::Uint8 => (8, false),
            TypeKind::Uint16 => (16, false),
            TypeKind::Uint32 => (32, false),
            TypeKind::Uint64 | TypeKind::Usize => (64, false),
            _ => return None,
        };
        Some(Self { bits, signed })
    }

    fn min(self) -> i128 {
        if self.signed { -(1i128 << (self.bits - 1)) } else { 0 }
    }

    fn max(self) -> i128 {
        if self.signed {
            (1i128 << (self.bits - 1)) - 1
        } else {
            (1i128 << self.bits) - 1
        }
    }

    fn fits(self, value: i128) -> bool {
        self.is_untyped() || (value >= self.min() && value <= self.max())
    }

    /// The low `bits` bits of `value`, read as this type.
    fn truncate(self, value: i128) -> i128 {
        if self.is_untyped() {
            return value;
        }
        let mask = (1i128 << self.bits) - 1;
        let low = value & mask;
        if self.signed && low > self.max() {
            low - (1i128 << self.bits)
        } else {
            low
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Value {
    Int(i128, IntKind),
    /// The value and whether it is an `f32`.
    Float(f64, bool),
    Bool(bool),
    Str(String),
    Void,
}

impl Value {
    fn into_const(self) -> Option<ConstValue> {
        Some(match self {
            // u64 values above i64::MAX keep their bit pattern, as the
            // runtime representation does.
            Value::Int(value, _) => ConstValue::Int(value as i64),
            Value::Float(value, _) => ConstValue::Float(value),
            Value::Bool(value) => ConstValue::Bool(value),
            Value::Str(text) => ConstValue::String(text),
            Value::Void => return None,
        })
    }
}

enum Flow {
    Normal,
    Break,
    Continue,
    Return(Value),
}

/// Source functions by their resolved (module-qualified) name.
pub(crate) fn function_table<'a>(
    items: &'a [Item],
    module_of: impl Fn(Span) -> Option<String>,
) -> HashMap<String, Option<&'a Item>> {
    let mut table: HashMap<String, Option<&'a Item>> = HashMap::new();
    for item in items {
        if let ItemKind::Fn { name, .. } = &item.node {
            let qualified = match module_of(item.span) {
                Some(module) => format!("{module}.{name}"),
                None => name.clone(),
            };
            // Several definitions are `@cfg` alternatives for different
            // targets: one compilation (a universal QZI) serves them all, so
            // none of them may be baked into a constant.
            table
                .entry(qualified)
                .and_modify(|entry| *entry = None)
                .or_insert(Some(item));
        }
    }
    table
}

/// Annotations by expression span: the last one recorded for a span wins,
/// as in code generation.
pub(crate) fn annotation_index(annotations: &[ExprAnnotation]) -> HashMap<(usize, usize), &ExprAnnotation> {
    annotations
        .iter()
        .map(|annotation| ((annotation.span.start, annotation.span.end), annotation))
        .collect()
}

pub(crate) struct ConstEvaluator<'a> {
    functions: &'a HashMap<String, Option<&'a Item>>,
    annotations: &'a HashMap<(usize, usize), &'a ExprAnnotation>,
    /// Values of module constants evaluated by this pass, by declaration
    /// span (constants the type checker folded carry their value in the
    /// annotation already).
    constants: &'a HashMap<(usize, usize), ConstValue>,
    /// Declaration spans of module constants not evaluated yet.
    pending: &'a std::collections::HashSet<(usize, usize)>,
    /// The evaluation read a pending constant: retry it later.
    pub(crate) waiting: bool,
    steps: u64,
    depth: usize,
    memory: usize,
    frames: Vec<Vec<HashMap<String, Value>>>,
    /// Names of the source functions the evaluation called.
    pub(crate) called: std::collections::BTreeSet<String>,
}

impl<'a> ConstEvaluator<'a> {
    pub(crate) fn new(
        functions: &'a HashMap<String, Option<&'a Item>>,
        annotations: &'a HashMap<(usize, usize), &'a ExprAnnotation>,
        constants: &'a HashMap<(usize, usize), ConstValue>,
        pending: &'a std::collections::HashSet<(usize, usize)>,
    ) -> Self {
        Self {
            functions,
            annotations,
            constants,
            pending,
            waiting: false,
            steps: 0,
            depth: 0,
            memory: 0,
            frames: vec![vec![HashMap::new()]],
            called: std::collections::BTreeSet::new(),
        }
    }

    /// Evaluate `expr` (a `const` initializer of type `declared`) to a
    /// constant, or explain why it is not known at compile time.
    pub(crate) fn evaluate(&mut self, expr: &Expr, declared: &TypeKind) -> Eval<ConstValue> {
        let value = self.expr(expr)?;
        let value = self.convert(value, declared, expr.span)?;
        match value.into_const() {
            Some(constant) => Ok(constant),
            None => fail(expr.span, "the initializer has no value"),
        }
    }

    fn tick(&mut self, span: Span) -> Eval<()> {
        self.steps += 1;
        if self.steps > STEP_LIMIT {
            return fail(
                span,
                format!("compile-time evaluation exceeded its step limit ({STEP_LIMIT} steps)"),
            );
        }
        Ok(())
    }

    fn annotation(&self, span: Span) -> Option<&'a ExprAnnotation> {
        self.annotations.get(&(span.start, span.end)).copied()
    }

    fn type_of(&self, expr: &Expr) -> Option<TypeKind> {
        self.annotation(expr.span).and_then(|annotation| annotation.ty.clone())
    }

    fn scopes(&mut self) -> &mut Vec<HashMap<String, Value>> {
        self.frames.last_mut().expect("an evaluation frame")
    }

    fn lookup(&self, name: &str) -> Option<&Value> {
        self.frames
            .last()?
            .iter()
            .rev()
            .find_map(|scope| scope.get(name))
    }

    fn assign(&mut self, name: &str, value: Value, span: Span) -> Eval<()> {
        for scope in self.scopes().iter_mut().rev() {
            if let Some(slot) = scope.get_mut(name) {
                *slot = value;
                return Ok(());
            }
        }
        fail(span, format!("assignment to `{name}`, which is not a local of the evaluation"))
    }

    fn bind(&mut self, name: &str, value: Value) {
        self.scopes()
            .last_mut()
            .expect("a scope")
            .insert(name.to_string(), value);
    }

    fn note_text(&mut self, text: &str, span: Span) -> Eval<()> {
        self.memory += text.len();
        if self.memory > MEMORY_LIMIT {
            return fail(
                span,
                format!("compile-time evaluation exceeded its memory limit ({MEMORY_LIMIT} bytes)"),
            );
        }
        Ok(())
    }

    /// `value` as a value of `ty` (an integer literal typed by its context,
    /// a parameter or a result).
    fn convert(&self, value: Value, ty: &TypeKind, span: Span) -> Eval<Value> {
        match (value, ty) {
            (Value::Int(raw, _), ty) if IntKind::of(ty).is_some() => {
                let kind = IntKind::of(ty).unwrap();
                if !kind.fits(raw) {
                    return fail(span, format!("{raw} does not fit in `{ty}`"));
                }
                Ok(Value::Int(raw, kind))
            }
            (Value::Int(raw, _), TypeKind::Float64) => Ok(Value::Float(raw as f64, false)),
            (Value::Float(value, _), TypeKind::Float64) => Ok(Value::Float(value, false)),
            (Value::Float(value, _), TypeKind::Float32) => Ok(Value::Float(value as f32 as f64, true)),
            (Value::Bool(value), TypeKind::Bool) => Ok(Value::Bool(value)),
            (Value::Str(text), TypeKind::Str) => Ok(Value::Str(text)),
            // A `String` result of D-035 text concatenation, as its text.
            (Value::Str(text), TypeKind::Named { name, type_args }) if name == "String" && type_args.is_empty() => {
                Ok(Value::Str(text))
            }
            (Value::Str(text), TypeKind::Ref { inner }) if matches!(inner.node, TypeKind::Str) => {
                Ok(Value::Str(text))
            }
            (Value::Void, TypeKind::Void) => Ok(Value::Void),
            (_, ty) => fail(span, format!("values of type `{ty}` are not evaluated at compile time")),
        }
    }

    fn from_const(&self, constant: &ConstValue, ty: Option<&TypeKind>, span: Span) -> Eval<Value> {
        let value = match constant {
            ConstValue::Int(raw) => {
                let kind = ty.and_then(IntKind::of);
                match kind {
                    // An unsigned 64-bit constant keeps its bit pattern. The
                    // value takes its type from where it is used.
                    Some(kind) if !kind.signed && kind.bits == 64 => {
                        return Ok(Value::Int(*raw as u64 as i128, IntKind::UNTYPED));
                    }
                    Some(_) => return Ok(Value::Int(*raw as i128, IntKind::UNTYPED)),
                    None if matches!(ty, Some(TypeKind::Float32 | TypeKind::Float64)) => {
                        Value::Float(*raw as f64, matches!(ty, Some(TypeKind::Float32)))
                    }
                    None => Value::Int(*raw as i128, IntKind::UNTYPED),
                }
            }
            ConstValue::Float(value) => Value::Float(*value, matches!(ty, Some(TypeKind::Float32))),
            ConstValue::Bool(value) => Value::Bool(*value),
            ConstValue::String(text) => Value::Str(text.clone()),
        };
        match ty {
            Some(ty) => self.convert(value, ty, span),
            None => Ok(value),
        }
    }

    fn expr(&mut self, expr: &Expr) -> Eval<Value> {
        let value = self.untyped_value(expr)?;
        // An integer has the type that the type checker gave its expression:
        // a constant that of its declaration, an `if` or `match` one that
        // holds every arm. Only a literal still takes that of its context.
        if let Value::Int(_, own) = value
            && crate::evaluation::literal_operand_value(expr).is_none()
            && let Some(ty) = self.type_of(expr)
            && let Some(kind) = IntKind::of(&ty)
            && kind != own
        {
            return self.convert(value, &ty, expr.span);
        }
        Ok(value)
    }

    /// The value of `expr`; `expr()` gives an integer its checked type.
    fn untyped_value(&mut self, expr: &Expr) -> Eval<Value> {
        self.tick(expr.span)?;
        // The type checker already folded this expression.
        if let Some(annotation) = self.annotation(expr.span)
            && let Some(constant) = &annotation.const_value
            && !matches!(&expr.node, ExprKind::Ident(name) if self.lookup(name).is_some())
        {
            return self.from_const(constant, annotation.ty.as_ref(), expr.span);
        }
        match &expr.node {
            ExprKind::Literal(literal) => self.literal(literal, expr),
            ExprKind::Group(inner) => self.expr(inner),
            ExprKind::Ident(name) => self.ident(name, expr),
            ExprKind::Unary { op, expr: operand } => self.unary(op, operand, expr),
            ExprKind::Binary { left, op, right } => self.binary(left, op, right, expr),
            ExprKind::Cast { expr: operand, ty } => {
                let value = self.expr(operand)?;
                self.cast(value, &ty.node, expr.span)
            }
            ExprKind::Call {
                callee,
                type_args,
                args,
                named_args,
            } => {
                if !type_args.is_empty() {
                    return fail(expr.span, "generic calls are not evaluated at compile time");
                }
                let target = self
                    .annotation(callee.span)
                    .and_then(|annotation| annotation.resolved_fn.clone())
                    .or_else(|| self.annotation(expr.span).and_then(|annotation| annotation.resolved_fn.clone()))
                    .or_else(|| match &callee.node {
                        ExprKind::Ident(name) => Some(name.clone()),
                        _ => None,
                    });
                let Some(target) = target else {
                    return fail(expr.span, "calls through function values are not evaluated at compile time");
                };
                self.call(&target, args, named_args, expr)
            }
            ExprKind::MethodCall {
                object,
                method,
                type_args,
                args,
                named_args,
            } => self.method_call(object, method, type_args, args, named_args, expr),
            ExprKind::Match { scrutinee, arms } => self.match_expr(scrutinee, arms, expr),
            ExprKind::Assign { target, value } => {
                let ExprKind::Ident(name) = &target.node else {
                    return fail(expr.span, "only local variables are assigned at compile time");
                };
                let value = self.expr(value)?;
                let value = match self.type_of(target) {
                    Some(ty) => self.convert(value, &ty, expr.span)?,
                    None => value,
                };
                self.assign(name, value, expr.span)?;
                Ok(Value::Void)
            }
            ExprKind::CompoundAssign { target, op, value } => {
                let ExprKind::Ident(name) = &target.node else {
                    return fail(expr.span, "only local variables are assigned at compile time");
                };
                let current = self.ident(name, target)?;
                let operand = self.expr(value)?;
                let op = match op {
                    CompoundAssignOp::Add => BinOpKind::Add,
                    CompoundAssignOp::Sub => BinOpKind::Sub,
                    CompoundAssignOp::Mul => BinOpKind::Mul,
                    CompoundAssignOp::Div => BinOpKind::Div,
                    CompoundAssignOp::Mod => BinOpKind::Mod,
                };
                let result = self.arithmetic(&op, current, operand, expr.span)?;
                self.assign(name, result, expr.span)?;
                Ok(Value::Void)
            }
            ExprKind::IncDec { expr: target, op, prefix } => {
                let ExprKind::Ident(name) = &target.node else {
                    return fail(expr.span, "only local variables are changed at compile time");
                };
                let current = self.ident(name, target)?;
                let Value::Int(_, kind) = current else {
                    return fail(expr.span, "`++`/`--` need an integer");
                };
                let op = match op {
                    IncDecOp::Inc => BinOpKind::Add,
                    IncDecOp::Dec => BinOpKind::Sub,
                };
                let result = self.arithmetic(&op, current.clone(), Value::Int(1, kind), expr.span)?;
                self.assign(name, result.clone(), expr.span)?;
                Ok(if *prefix { result } else { current })
            }
            ExprKind::Field { name, .. } => self.constant(name, expr),
            ExprKind::Spread(_)
            | ExprKind::StructInit { .. }
            | ExprKind::ArrayLit(_)
            | ExprKind::Index { .. }
            | ExprKind::Try { .. }
            | ExprKind::Closure { .. } => fail(
                expr.span,
                "only numbers, `bool` and `str` values are evaluated at compile time",
            ),
        }
    }

    fn literal(&mut self, literal: &Literal, expr: &Expr) -> Eval<Value> {
        let ty = self.type_of(expr);
        match literal {
            Literal::Int(raw) => {
                let raw = *raw as i128;
                match ty.as_ref() {
                    Some(TypeKind::Float32) => Ok(Value::Float(raw as f32 as f64, true)),
                    Some(TypeKind::Float64) => Ok(Value::Float(raw as f64, false)),
                    // An integer literal takes the type of its context.
                    _ => Ok(Value::Int(raw, IntKind::UNTYPED)),
                }
            }
            Literal::Float(value) => match ty.as_ref() {
                Some(TypeKind::Float32) => Ok(Value::Float(*value as f32 as f64, true)),
                _ => Ok(Value::Float(*value, false)),
            },
            // Every literal is a format string (D-020): `{{` is one brace,
            // and a placeholder formats at run time (`"{n} ab".len()` folded
            // the template's length: plan C20bw).
            Literal::String(text) => match crate::parser::format::classify_string_literal(text) {
                crate::parser::format::StringLiteralForm::Plain(plain) => {
                    self.note_text(&plain, expr.span)?;
                    Ok(Value::Str(plain))
                }
                _ => fail(expr.span, "an interpolated string literal is not evaluated at compile time"),
            },
            Literal::Bool(value) => Ok(Value::Bool(*value)),
            Literal::Bytes(_) => fail(expr.span, "byte strings are not evaluated at compile time"),
        }
    }

    fn ident(&mut self, name: &str, expr: &Expr) -> Eval<Value> {
        if let Some(value) = self.lookup(name) {
            return Ok(value.clone());
        }
        self.constant(name, expr)
    }

    /// The value of the module constant `expr` names (`NAME`, `module.NAME`).
    fn constant(&mut self, name: &str, expr: &Expr) -> Eval<Value> {
        if let Some(annotation) = self.annotation(expr.span) {
            if let Some(binding) = &annotation.resolved_binding
                && self.pending.contains(&(binding.span.start, binding.span.end))
            {
                self.waiting = true;
                return fail(expr.span, format!("it uses `{name}`, whose value is not known"));
            }
            if let Some(constant) = &annotation.const_value {
                return self.from_const(constant, annotation.ty.as_ref(), expr.span);
            }
            if let Some(binding) = &annotation.resolved_binding
                && let Some(constant) = self.constants.get(&(binding.span.start, binding.span.end))
            {
                return self.from_const(constant, annotation.ty.as_ref(), expr.span);
            }
        }
        fail(
            expr.span,
            format!("`{name}` is not a constant (only constants and locals of the evaluation are read)"),
        )
    }

    fn unary(&mut self, op: &UnaryOpKind, operand: &Expr, expr: &Expr) -> Eval<Value> {
        let value = self.expr(operand)?;
        match (op, value) {
            (UnaryOpKind::Neg, Value::Int(raw, kind)) => {
                let result = -raw;
                if !kind.fits(result) {
                    return fail(expr.span, "the program panics here: attempt to negate with overflow");
                }
                Ok(Value::Int(result, kind))
            }
            (UnaryOpKind::Neg, Value::Float(value, single)) => Ok(Value::Float(-value, single)),
            (UnaryOpKind::Not, Value::Bool(value)) => Ok(Value::Bool(!value)),
            _ => fail(expr.span, "this operator is not evaluated at compile time"),
        }
    }

    fn binary(&mut self, left: &Expr, op: &BinOpKind, right: &Expr, expr: &Expr) -> Eval<Value> {
        match op {
            BinOpKind::AndAnd | BinOpKind::OrOr => {
                let Value::Bool(first) = self.expr(left)? else {
                    return fail(left.span, "`&&`/`||` need `bool` operands");
                };
                if matches!(op, BinOpKind::AndAnd) != first {
                    return Ok(Value::Bool(first));
                }
                let Value::Bool(second) = self.expr(right)? else {
                    return fail(right.span, "`&&`/`||` need `bool` operands");
                };
                Ok(Value::Bool(second))
            }
            _ => {
                let mut first = self.expr(left)?;
                let mut second = self.expr(right)?;
                // A shift of a literal, or an operation of two literals the
                // type checker did not fold, has the expression's type.
                if let Value::Int(a, left_kind) = first
                    && left_kind.is_untyped()
                    && (matches!(op, BinOpKind::Shl | BinOpKind::Shr)
                        || matches!(second, Value::Int(_, right_kind) if right_kind.is_untyped()))
                    && let Some(kind) = self.type_of(expr).as_ref().and_then(IntKind::of)
                {
                    if !kind.fits(a) {
                        return fail(left.span, format!("{a} does not fit in `{}`", self.type_of(expr).unwrap()));
                    }
                    first = Value::Int(a, kind);
                }
                // Likewise a float literal next to an `f32` operand is an `f32`.
                if let (Value::Float(a, left_single), Value::Float(b, right_single)) = (&first, &second)
                    && left_single != right_single
                {
                    if is_float_literal(right) {
                        second = Value::Float(if *left_single { *b as f32 as f64 } else { *b }, *left_single);
                    } else if is_float_literal(left) {
                        first = Value::Float(if *right_single { *a as f32 as f64 } else { *a }, *right_single);
                    }
                }
                let result = self.arithmetic(op, first, second, expr.span)?;
                if let (Value::Str(text), true) = (&result, matches!(op, BinOpKind::Add)) {
                    self.note_text(&text.clone(), expr.span)?;
                }
                Ok(result)
            }
        }
    }

    fn arithmetic(&self, op: &BinOpKind, first: Value, second: Value, span: Span) -> Eval<Value> {
        use BinOpKind::*;
        match (first, second) {
            (Value::Int(a, left_kind), Value::Int(b, right_kind)) => {
                // An untyped literal operand takes the other operand's type.
                let (kind, other) = match (left_kind.is_untyped(), right_kind.is_untyped()) {
                    (true, false) if !matches!(op, Shl | Shr) => (right_kind, right_kind),
                    (false, true) => (left_kind, left_kind),
                    _ => (left_kind, right_kind),
                };
                if !kind.fits(a) || (!matches!(op, Shl | Shr) && !other.fits(b)) {
                    return fail(span, "a literal does not fit the type of the other operand");
                }
                // A shift's count may have another integer type.
                if matches!(op, Shl | Shr) {
                    if b < 0 || b >= kind.bits as i128 {
                        return fail(span, "shift counts outside the type width are not evaluated at compile time");
                    }
                    let shifted = match op {
                        Shl => kind.truncate(a << b),
                        _ => a >> b,
                    };
                    return Ok(Value::Int(shifted, kind));
                }
                // Of two widths the operation has the wider type (D-051).
                let kind = if kind.signed == other.signed && other.bits > kind.bits { other } else { kind };
                if kind.signed != other.signed {
                    return fail(span, "operands of different integer types");
                }
                let overflow = |verb: &str| -> Eval<Value> {
                    fail(span, format!("the program panics here: attempt to {verb} with overflow"))
                };
                let checked = |result: i128, verb: &str| -> Eval<Value> {
                    if kind.fits(result) { Ok(Value::Int(result, kind)) } else { overflow(verb) }
                };
                match op {
                    Add => checked(a + b, "add"),
                    Sub => checked(a - b, "subtract"),
                    Mul => match a.checked_mul(b) {
                        Some(result) => checked(result, "multiply"),
                        None => overflow("multiply"),
                    },
                    Div | Mod if b == 0 => fail(
                        span,
                        if matches!(op, Div) {
                            "the program panics here: attempt to divide by zero"
                        } else {
                            "the program panics here: attempt to calculate the remainder with a divisor of zero"
                        },
                    ),
                    // Truncating division and remainder, like the hardware.
                    Div => checked(a / b, "divide"),
                    Mod => {
                        if !kind.is_untyped() && kind.signed && a == kind.min() && b == -1 {
                            return overflow("calculate the remainder");
                        }
                        Ok(Value::Int(a % b, kind))
                    }
                    Pow => {
                        if b < 0 {
                            return fail(span, "the program panics here: negative integer exponent");
                        }
                        // Exact: by squaring, failing as soon as a needed
                        // factor leaves the type (D-016).
                        let overflow = || fail(span, "the program panics here: attempt to raise to a power with overflow");
                        let (mut result, mut base, mut exponent): (i128, i128, i128) = (1, a, b);
                        while exponent > 0 {
                            if exponent & 1 == 1 {
                                result = match result.checked_mul(base) {
                                    Some(next) if kind.fits(next) => next,
                                    _ => return overflow(),
                                };
                            }
                            exponent >>= 1;
                            if exponent > 0 {
                                base = match base.checked_mul(base) {
                                    // |base| beyond the type is only harmful if
                                    // it is multiplied in later; its square then
                                    // overflows the result too.
                                    Some(next) if next.unsigned_abs() <= (kind.max() as u128) * 2 + 1 => next,
                                    _ => return overflow(),
                                };
                            }
                        }
                        Ok(Value::Int(result, kind))
                    }
                    BitAnd => Ok(Value::Int(a & b, kind)),
                    BitOr => Ok(Value::Int(a | b, kind)),
                    BitXor => Ok(Value::Int(kind.truncate(a ^ b), kind)),
                    Lt => Ok(Value::Bool(a < b)),
                    Gt => Ok(Value::Bool(a > b)),
                    LtEq => Ok(Value::Bool(a <= b)),
                    GtEq => Ok(Value::Bool(a >= b)),
                    EqEq => Ok(Value::Bool(a == b)),
                    NotEq => Ok(Value::Bool(a != b)),
                    AndAnd | OrOr | Shl | Shr => unreachable!("handled above"),
                }
            }
            (Value::Float(_, true), Value::Float(_, true)) => fail(
                span,
                "`f32` arithmetic is not evaluated at compile time (the program may keep extra precision)",
            ),
            (Value::Float(a, single), Value::Float(b, other)) if single == other => {
                let round = |value: f64| if single { value as f32 as f64 } else { value };
                match op {
                    Add => Ok(Value::Float(round(a + b), single)),
                    Sub => Ok(Value::Float(round(a - b), single)),
                    Mul => Ok(Value::Float(round(a * b), single)),
                    Div => Ok(Value::Float(round(a / b), single)),
                    Lt => Ok(Value::Bool(a < b)),
                    Gt => Ok(Value::Bool(a > b)),
                    LtEq => Ok(Value::Bool(a <= b)),
                    GtEq => Ok(Value::Bool(a >= b)),
                    EqEq => Ok(Value::Bool(a == b)),
                    NotEq => Ok(Value::Bool(a != b)),
                    _ => fail(span, "this floating-point operator is not evaluated at compile time"),
                }
            }
            (Value::Bool(a), Value::Bool(b)) => match op {
                EqEq => Ok(Value::Bool(a == b)),
                NotEq => Ok(Value::Bool(a != b)),
                BitAnd => Ok(Value::Bool(a & b)),
                BitOr => Ok(Value::Bool(a | b)),
                BitXor => Ok(Value::Bool(a ^ b)),
                _ => fail(span, "this `bool` operator is not evaluated at compile time"),
            },
            (Value::Str(a), Value::Str(b)) => match op {
                // Byte-wise comparison, like the runtime (D-030).
                EqEq => Ok(Value::Bool(a == b)),
                NotEq => Ok(Value::Bool(a != b)),
                Lt => Ok(Value::Bool(a.as_bytes() < b.as_bytes())),
                Gt => Ok(Value::Bool(a.as_bytes() > b.as_bytes())),
                LtEq => Ok(Value::Bool(a.as_bytes() <= b.as_bytes())),
                GtEq => Ok(Value::Bool(a.as_bytes() >= b.as_bytes())),
                Add => Ok(Value::Str(a + &b)),
                _ => fail(span, "this `str` operator is not evaluated at compile time"),
            },
            _ => fail(span, "this operation is not evaluated at compile time"),
        }
    }

    fn cast(&self, value: Value, target: &TypeKind, span: Span) -> Eval<Value> {
        match (value, IntKind::of(target)) {
            // D-021: integer `as` keeps the low bits of the target type.
            (Value::Int(raw, _), Some(kind)) => Ok(Value::Int(kind.truncate(raw), kind)),
            (Value::Float(value, _), None) if matches!(target, TypeKind::Float64) => {
                Ok(Value::Float(value, false))
            }
            (Value::Float(value, _), None) if matches!(target, TypeKind::Float32) => {
                Ok(Value::Float(value as f32 as f64, true))
            }
            (Value::Bool(value), None) if matches!(target, TypeKind::Bool) => Ok(Value::Bool(value)),
            _ => fail(span, format!("this cast to `{target}` is not evaluated at compile time")),
        }
    }

    fn method_call(
        &mut self,
        object: &Expr,
        method: &str,
        type_args: &[crate::parser::ast::Type],
        args: &[Expr],
        named_args: &[(String, Expr)],
        expr: &Expr,
    ) -> Eval<Value> {
        // A module function called through its namespace (`limits.twice()`).
        if let Some(target) = self
            .annotation(expr.span)
            .and_then(|annotation| annotation.resolved_fn.clone())
            && self.functions.contains_key(&target)
        {
            if !type_args.is_empty() {
                return fail(expr.span, "generic calls are not evaluated at compile time");
            }
            return self.call(&target, args, named_args, expr);
        }
        let receiver = self.expr(object)?;
        if !args.is_empty() || !named_args.is_empty() {
            return fail(expr.span, format!("method `{method}` is not evaluated at compile time"));
        }
        match (receiver, method) {
            (Value::Str(text), "bytes_len") => Ok(Value::Int(text.len() as i128, IntKind { bits: 64, signed: false })),
            (Value::Str(text), "len" | "rune_len") => {
                Ok(Value::Int(text.chars().count() as i128, IntKind { bits: 64, signed: false }))
            }
            (Value::Str(text), "is_empty") => Ok(Value::Bool(text.is_empty())),
            (Value::Str(text), "as_str") => Ok(Value::Str(text)),
            _ => fail(expr.span, format!("method `{method}` is not evaluated at compile time")),
        }
    }

    fn call(&mut self, target: &str, args: &[Expr], named_args: &[(String, Expr)], expr: &Expr) -> Eval<Value> {
        // D-035: `a + b` on text, lowered into these prelude calls.
        if matches!(
            target,
            "string.__text_concat" | "string.__string_plus_str" | "string.__string_plus_string" | "string.__str_plus_string"
        ) && named_args.is_empty()
            && let [left, right] = args
        {
            return match (self.expr(left)?, self.expr(right)?) {
                (Value::Str(left), Value::Str(right)) => Ok(Value::Str(left + &right)),
                _ => fail(expr.span, "`+` on text needs text operands"),
            };
        }
        let item = match self.functions.get(target).copied() {
            Some(Some(item)) => item,
            Some(None) => {
                return fail(
                    expr.span,
                    format!("`{target}` has target-specific (`@cfg`) definitions"),
                );
            }
            None => return fail(expr.span, format!("`{target}` is not a source function")),
        };
        let ItemKind::Fn {
            name: function_name,
            generic_params,
            params,
            return_ty,
            body,
            attributes,
            unsafe_fn,
            c_variadic,
            ..
        } = &item.node
        else {
            return fail(expr.span, format!("`{target}` is not a function"));
        };
        let Some(body) = body else {
            return fail(expr.span, format!("`{target}` has no Quazi body (intrinsic or foreign)"));
        };
        if !generic_params.is_empty() {
            return fail(expr.span, format!("generic function `{target}` is not evaluated at compile time"));
        }
        if *unsafe_fn || *c_variadic || params.iter().any(|param| param.variadic) {
            return fail(
                expr.span,
                format!("`{target}` is unsafe or variadic (formatting and I/O run only at run time)"),
            );
        }
        if !attributes.is_empty() {
            return fail(expr.span, format!("`{target}` has attributes and is not evaluated at compile time"));
        }
        if self.depth >= DEPTH_LIMIT {
            return fail(
                expr.span,
                format!("compile-time evaluation exceeded its call depth limit ({DEPTH_LIMIT} nested calls)"),
            );
        }
        self.called.insert(function_name.clone());
        // Arguments in source order; named ones by parameter name.
        let mut values: Vec<Option<Value>> = vec![None; params.len()];
        for (index, arg) in args.iter().enumerate() {
            if index >= params.len() {
                return fail(arg.span, "too many arguments");
            }
            values[index] = Some(self.expr(arg)?);
        }
        for (name, arg) in named_args {
            let Some(index) = params.iter().position(|param| &param.name == name) else {
                return fail(arg.span, format!("no parameter `{name}`"));
            };
            values[index] = Some(self.expr(arg)?);
        }
        let mut frame = HashMap::new();
        for (param, value) in params.iter().zip(values) {
            let Some(value) = value else {
                return fail(expr.span, format!("missing argument `{}`", param.name));
            };
            let value = self.convert(value, &param.ty.node, expr.span)?;
            frame.insert(param.name.clone(), value);
        }
        self.depth += 1;
        self.frames.push(vec![frame]);
        let flow = self.block(body);
        self.frames.pop();
        self.depth -= 1;
        let value = match flow? {
            Flow::Return(value) => value,
            Flow::Normal => Value::Void,
            Flow::Break | Flow::Continue => return fail(expr.span, "`break` outside a loop"),
        };
        self.convert(value, &return_ty.node, expr.span)
    }

    fn match_expr(&mut self, scrutinee: &Expr, arms: &[MatchArm], expr: &Expr) -> Eval<Value> {
        let value = self.expr(scrutinee)?;
        for arm in arms {
            let matched = match &arm.pattern.node {
                PatternKind::Wildcard => true,
                PatternKind::Bind(_) => true,
                PatternKind::Literal(literal) => match (literal, &value) {
                    // The runtime compares 64-bit register words.
                    (LiteralValue::Int(raw), Value::Int(actual, _)) => *raw as u64 == *actual as u64,
                    (LiteralValue::Bool(raw), Value::Bool(actual)) => raw == actual,
                    (LiteralValue::Str(raw), Value::Str(actual)) => raw == actual,
                    // A negative literal pattern and float patterns.
                    _ => return fail(arm.pattern.span, "this pattern is not evaluated at compile time"),
                },
                _ => return fail(arm.pattern.span, "this pattern is not evaluated at compile time"),
            };
            if !matched {
                continue;
            }
            self.scopes().push(HashMap::new());
            if let PatternKind::Bind(name) = &arm.pattern.node {
                self.bind(name, value.clone());
            }
            let guard = match &arm.guard {
                Some(guard) => match self.expr(guard) {
                    Ok(Value::Bool(passed)) => Ok(passed),
                    Ok(_) => fail(guard.span, "a guard must be `bool`"),
                    Err(error) => Err(error),
                },
                None => Ok(true),
            };
            let result = match guard {
                Ok(true) => Some(self.expr(&arm.expr)),
                Ok(false) => None,
                Err(error) => Some(Err(error)),
            };
            self.scopes().pop();
            if let Some(result) = result {
                return result;
            }
        }
        fail(expr.span, "no `match` arm applies")
    }

    fn block(&mut self, block: &Block) -> Eval<Flow> {
        self.scopes().push(HashMap::new());
        let mut flow = Ok(Flow::Normal);
        for stmt in &block.stmts {
            match self.stmt(stmt) {
                Ok(Flow::Normal) => {}
                other => {
                    flow = other;
                    break;
                }
            }
        }
        self.scopes().pop();
        flow
    }

    fn condition(&mut self, expr: &Expr) -> Eval<bool> {
        match self.expr(expr)? {
            Value::Bool(value) => Ok(value),
            _ => fail(expr.span, "a condition must be `bool`"),
        }
    }

    fn stmt(&mut self, stmt: &Stmt) -> Eval<Flow> {
        self.tick(stmt.span)?;
        match &stmt.node {
            StmtKind::Var { name, ty, value, .. } => {
                let Some(value) = value else {
                    return fail(stmt.span, format!("`{name}` has no initial value"));
                };
                let mut result = self.expr(value)?;
                let declared = ty.as_ref().map(|ty| ty.node.clone()).or_else(|| self.type_of(value));
                if let Some(declared) = declared {
                    result = self.convert(result, &declared, value.span)?;
                }
                self.bind(name, result);
                Ok(Flow::Normal)
            }
            StmtKind::Const { name, ty, value, .. } => {
                let mut result = self.expr(value)?;
                let declared = ty.as_ref().map(|ty| ty.node.clone()).or_else(|| self.type_of(value));
                if let Some(declared) = declared {
                    result = self.convert(result, &declared, value.span)?;
                }
                self.bind(name, result);
                Ok(Flow::Normal)
            }
            StmtKind::Return(value) => match value {
                Some(value) => Ok(Flow::Return(self.expr(value)?)),
                None => Ok(Flow::Return(Value::Void)),
            },
            StmtKind::If {
                condition,
                then_block,
                else_if,
                else_block,
            } => {
                if self.condition(condition)? {
                    return self.block(then_block);
                }
                for (condition, block) in else_if {
                    if self.condition(condition)? {
                        return self.block(block);
                    }
                }
                match else_block {
                    Some(block) => self.block(block),
                    None => Ok(Flow::Normal),
                }
            }
            StmtKind::For { kind, body } => self.for_loop(kind, body, stmt.span),
            StmtKind::Break => Ok(Flow::Break),
            StmtKind::Continue => Ok(Flow::Continue),
            StmtKind::ExprStmt(expr) => {
                self.expr(expr)?;
                Ok(Flow::Normal)
            }
            StmtKind::CfgBlock { .. } => fail(stmt.span, "`@cfg` blocks are not evaluated at compile time"),
            StmtKind::UnsafeBlock { .. } => fail(stmt.span, "`unsafe` blocks are not evaluated at compile time"),
        }
    }

    /// Run one loop body; `Some` ends the loop with that flow.
    fn loop_body(&mut self, body: &Block) -> Eval<Option<Flow>> {
        match self.block(body)? {
            Flow::Break => Ok(Some(Flow::Normal)),
            Flow::Return(value) => Ok(Some(Flow::Return(value))),
            Flow::Normal | Flow::Continue => Ok(None),
        }
    }

    fn for_loop(&mut self, kind: &ForLoop, body: &Block, span: Span) -> Eval<Flow> {
        match kind {
            ForLoop::Cond { condition } => loop {
                self.tick(span)?;
                if let Some(condition) = condition
                    && !self.condition(condition)?
                {
                    return Ok(Flow::Normal);
                }
                if let Some(flow) = self.loop_body(body)? {
                    return Ok(flow);
                }
            },
            ForLoop::CStyle {
                init,
                condition,
                update,
            } => {
                self.scopes().push(HashMap::new());
                let result = (|| {
                    if let Some(init) = init {
                        self.stmt(init)?;
                    }
                    loop {
                        self.tick(span)?;
                        if let Some(condition) = condition
                            && !self.condition(condition)?
                        {
                            return Ok(Flow::Normal);
                        }
                        if let Some(flow) = self.loop_body(body)? {
                            return Ok(flow);
                        }
                        if let Some(update) = update {
                            self.expr(update)?;
                        }
                    }
                })();
                self.scopes().pop();
                result
            }
            ForLoop::Each { vars, iter, .. } => {
                let ForIter::Range { start, end, inclusive } = iter else {
                    return fail(span, "only `for` over integer ranges is evaluated at compile time");
                };
                let [var] = vars.as_slice() else {
                    return fail(span, "only one loop variable over a range");
                };
                let (Value::Int(first, start_kind), Value::Int(last, end_kind)) = (self.expr(start)?, self.expr(end)?)
                else {
                    return fail(span, "a range needs integer bounds");
                };
                // A literal bound takes the type of the other bound, and of
                // two types the wider one counts (D-051); two literals give
                // the loop variable its checked type.
                let kind = match (start_kind.is_untyped(), end_kind.is_untyped()) {
                    (true, false) => end_kind,
                    (false, true) => start_kind,
                    (false, false) if end_kind.bits > start_kind.bits => end_kind,
                    (false, false) => start_kind,
                    (true, true) => match self.type_of(start).as_ref().and_then(IntKind::of) {
                        Some(kind) => kind,
                        None => return fail(span, "the range has no known integer type"),
                    },
                };
                if !kind.fits(first) || !kind.fits(last) {
                    return fail(span, "a range bound does not fit the loop variable's type");
                }
                let last = if *inclusive { last } else { last - 1 };
                let mut current = first;
                while current <= last {
                    self.tick(span)?;
                    self.scopes().push(HashMap::new());
                    self.bind(var, Value::Int(current, kind));
                    let flow = self.loop_body(body);
                    // The variable is the counter: the body may change it.
                    let counter = self.scopes().pop().and_then(|mut scope| scope.remove(var));
                    if let Some(flow) = flow? {
                        return Ok(flow);
                    }
                    match counter {
                        Some(Value::Int(value, _)) => current = value + 1,
                        _ => return fail(span, "the loop variable lost its integer value"),
                    }
                }
                Ok(Flow::Normal)
            }
        }
    }
}

/// A module constant whose initializer the type checker could not fold:
/// it is evaluated after function bodies are checked.
#[derive(Debug, Clone)]
pub(crate) struct DeferredConstant {
    pub name: String,
    /// The symbol name the constant is registered under.
    pub register_name: String,
    pub declared: TypeKind,
    pub value: Expr,
}

/// A floating-point literal, possibly negated or parenthesized.
fn is_float_literal(expr: &Expr) -> bool {
    match &expr.node {
        ExprKind::Literal(Literal::Float(_)) => true,
        ExprKind::Group(inner) => is_float_literal(inner),
        ExprKind::Unary {
            op: UnaryOpKind::Neg,
            expr: inner,
        } => is_float_literal(inner),
        _ => false,
    }
}

/// Whether `expr` contains a call: only then can evaluation know more than
/// the type checker's folding.
fn contains_call(expr: &Expr) -> bool {
    match &expr.node {
        ExprKind::Call { .. } | ExprKind::MethodCall { .. } => true,
        ExprKind::Group(inner) | ExprKind::Cast { expr: inner, .. } | ExprKind::Unary { expr: inner, .. } => {
            contains_call(inner)
        }
        ExprKind::Binary { left, right, .. } => contains_call(left) || contains_call(right),
        ExprKind::Match { scrutinee, arms } => {
            contains_call(scrutinee) || arms.iter().any(|arm| contains_call(&arm.expr))
        }
        _ => false,
    }
}

/// Local `const` statements (with their declared types) of a block tree.
fn local_constants<'b>(block: &'b Block, out: &mut Vec<(&'b Expr, Option<&'b TypeKind>)>) {
    for stmt in &block.stmts {
        match &stmt.node {
            StmtKind::Const { value, ty, .. } => out.push((value, ty.as_ref().map(|ty| &ty.node))),
            StmtKind::If {
                then_block,
                else_if,
                else_block,
                ..
            } => {
                local_constants(then_block, out);
                for (_, block) in else_if {
                    local_constants(block, out);
                }
                if let Some(block) = else_block {
                    local_constants(block, out);
                }
            }
            StmtKind::For { body, .. }
            | StmtKind::CfgBlock { body, .. }
            | StmtKind::UnsafeBlock { body } => local_constants(body, out),
            _ => {}
        }
    }
}

fn function_bodies<'b>(items: &'b [Item], out: &mut Vec<&'b Block>) {
    for item in items {
        match &item.node {
            ItemKind::Fn { body: Some(body), .. } => out.push(body),
            ItemKind::Impl { methods, .. } => function_bodies(methods, out),
            _ => {}
        }
    }
}

impl super::Analyzer {
    /// D-032: evaluate the module constants the type checker deferred (an
    /// error when that fails: a module constant requires a value) and fold
    /// local `const` initializers whose calls can be evaluated (silently left
    /// to run time otherwise).
    pub(super) fn evaluate_compile_time_constants(&mut self, program: &crate::parser::ast::Program) {
        let deferred = std::mem::take(&mut self.deferred_module_constants);
        let mut module_results: Vec<(DeferredConstant, Eval<ConstValue>)> = Vec::new();
        let mut local_results: Vec<(Span, ConstValue)> = Vec::new();
        let mut compile_time_functions = std::collections::BTreeSet::new();
        // Module constants the type checker already knows, by declaration:
        // a deferred constant may use one declared after it.
        let known: Vec<((usize, usize), ConstValue)> = program
            .items
            .iter()
            .filter_map(|item| {
                let ItemKind::Const { name, .. } = &item.node else { return None };
                let register_name = match self.module_path_for_span(item.span) {
                    Some(module) => format!("{module}.{name}"),
                    None => name.clone(),
                };
                let symbol = self.resolve_symbol(&register_name)?;
                Some(((symbol.span.start, symbol.span.end), symbol.const_value?))
            })
            .collect();
        let declaration_spans: Vec<Option<Span>> = deferred
            .iter()
            .map(|constant| self.resolve_symbol(&constant.register_name).map(|symbol| symbol.span))
            .collect();
        {
            let functions = function_table(&program.items, |span| self.module_path_for_span(span));
            let annotations = annotation_index(&self.annotated_exprs);
            let mut constants: HashMap<(usize, usize), ConstValue> = known.into_iter().collect();
            // A constant may use constants of other files, which can come
            // later: evaluate in rounds until no waiting constant progresses.
            let mut pending: std::collections::HashSet<(usize, usize)> = declaration_spans
                .iter()
                .flatten()
                .map(|span| (span.start, span.end))
                .collect();
            // `None`: not evaluated yet, or it read a pending constant.
            let mut results: Vec<Option<Eval<ConstValue>>> = vec![None; deferred.len()];
            let mut last_waiting: Vec<Option<NotConstant>> = vec![None; deferred.len()];
            loop {
                let mut progressed = false;
                for (index, constant) in deferred.iter().enumerate() {
                    if results[index].is_some() {
                        continue;
                    }
                    let mut evaluator = ConstEvaluator::new(&functions, &annotations, &constants, &pending);
                    let result = evaluator.evaluate(&constant.value, &constant.declared);
                    if evaluator.waiting
                        && let Err(error) = result
                    {
                        last_waiting[index] = Some(error);
                        continue;
                    }
                    compile_time_functions.extend(evaluator.called);
                    if let Some(span) = declaration_spans[index] {
                        pending.remove(&(span.start, span.end));
                        if let Ok(value) = &result {
                            constants.insert((span.start, span.end), value.clone());
                        }
                    }
                    results[index] = Some(result);
                    progressed = true;
                }
                if !progressed || results.iter().all(Option::is_some) {
                    break;
                }
            }
            for ((constant, result), waiting) in deferred.into_iter().zip(results).zip(last_waiting) {
                let result = result.unwrap_or_else(|| {
                    let error = waiting.expect("an unevaluated constant waited on another");
                    Err(NotConstant {
                        reason: format!(
                            "{} (constants that depend on each other, or on a constant that cannot be evaluated)",
                            error.reason
                        ),
                        ..error
                    })
                });
                module_results.push((constant, result));
            }
            let mut bodies = Vec::new();
            function_bodies(&program.items, &mut bodies);
            let mut locals = Vec::new();
            for body in bodies {
                local_constants(body, &mut locals);
            }
            let no_pending = std::collections::HashSet::new();
            for (value, declared) in locals {
                let Some(annotation) = annotations.get(&(value.span.start, value.span.end)) else {
                    continue;
                };
                if annotation.const_value.is_some() || !contains_call(value) {
                    continue;
                }
                let Some(declared) = declared.cloned().or_else(|| annotation.ty.clone()) else {
                    continue;
                };
                // An owned `String` local stays a run-time value: only a
                // module `str` constant turns compile-time text into static data.
                if matches!(&declared, TypeKind::Named { .. }) {
                    continue;
                }
                if let Ok(constant) = ConstEvaluator::new(&functions, &annotations, &constants, &no_pending)
                    .evaluate(value, &declared)
                {
                    local_results.push((value.span, constant));
                }
            }
        }
        self.compile_time_functions.extend(compile_time_functions);
        for ((constant, result), declaration) in module_results.into_iter().zip(declaration_spans) {
            match result {
                Ok(value) => {
                    self.set_symbol_const_value(&constant.register_name, Some(value.clone()));
                    let Some(declaration) = declaration else { continue };
                    for annotation in &mut self.annotated_exprs {
                        // Uses of the constant, and its initializer (the
                        // QZI interface writes the computed value).
                        if annotation.span == constant.value.span
                            || annotation
                                .resolved_binding
                                .as_ref()
                                .is_some_and(|binding| binding.span == declaration)
                        {
                            annotation.const_value = Some(value.clone());
                        }
                    }
                }
                Err(not_constant) => {
                    let location = if not_constant.span == constant.value.span {
                        String::new()
                    } else {
                        format!(" (at {})", self.describe_span(not_constant.span))
                    };
                    let subject = if super::array_lengths::is_array_length_const(&constant.name) {
                        "the array length".to_string()
                    } else {
                        format!("module-level const `{}`", constant.name)
                    };
                    self.push_error(
                        constant.value.span,
                        "S06",
                        format!("{subject} must be known at compile time, but {}{location}", not_constant.reason),
                    );
                }
            }
        }
        for (span, value) in local_results {
            for annotation in &mut self.annotated_exprs {
                if annotation.span == span {
                    annotation.const_value = Some(value.clone());
                }
            }
            self.constant_evaluations.push(super::types::ConstantEvaluation { span, value });
        }
    }
}
