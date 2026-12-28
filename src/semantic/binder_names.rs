// Quazi Programming Language
// Copyright (c) 2026 quazilang
// SPDX-License-Identifier: 0BSD

//! Keep type parameters apart from type aliases of the same name.
//!
//! Aliases share one table, so a program's `type T = i64;` was taken for the
//! `T` of every generic declaration whose signature is read outside its own
//! scope (`Array.new()` returned `Array[i64]`, plan C20hm). A type parameter
//! is a name of its item only: renaming it there changes no meaning.
use super::*;
use crate::lexer::Lexer;
use crate::lexer::token::{Token, TokenKind};
use crate::parser::ast::{AttrArg, AttrVal, ForLoop, Literal, Pattern, PatternKind, Type};
use crate::parser::format::{placeholder_close, split_placeholder_spec};
use crate::parser::visit::{MutVisitor, walk_expr, walk_item, walk_pattern, walk_stmt, walk_type};

/// A program whose type parameters share no name with an alias.
pub(crate) struct SeparatedParameters {
    pub program: Program,
    /// Each new parameter name and the one the source spells.
    spelled: HashMap<String, String>,
}

impl SeparatedParameters {
    /// Name the parameters in messages as the source does.
    pub(crate) fn restore_messages(&self, report: &mut SemanticReport) {
        let messages = (report.errors.iter_mut().map(|error| &mut error.message))
            .chain(report.warnings.iter_mut().flat_map(|warning| {
                std::iter::once(&mut warning.message).chain(&mut warning.suggestions)
            }))
            .chain(report.suggestions.iter_mut().map(|suggestion| &mut suggestion.message));
        for message in messages {
            *message = replace_words(message, |word| self.spelled.get(word));
        }
    }
}

/// `text` with every word that `replacement` knows replaced.
fn replace_words<'a>(text: &str, replacement: impl Fn(&str) -> Option<&'a String>) -> String {
    let mut replaced = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(is_word_character) {
        let (between, tail) = rest.split_at(start);
        let (word, after) = tail.split_at(tail.find(|c| !is_word_character(c)).unwrap_or(tail.len()));
        replaced.push_str(between);
        replaced.push_str(replacement(word).map_or(word, String::as_str));
        rest = after;
    }
    replaced.push_str(rest);
    replaced
}

fn is_word_character(character: char) -> bool {
    character.is_alphanumeric() || character == '_'
}

/// Rename the type parameters that share the name of an alias; `None` when
/// there is none. `sources` tells which files see an alias.
pub(crate) fn separate_type_parameters(program: &Program, sources: &[SourceFile]) -> Option<SeparatedParameters> {
    let aliases: Vec<(&str, Span)> = program
        .items
        .iter()
        .filter_map(|item| match &item.node {
            ItemKind::TypeAlias { name, .. } => Some((name.as_str(), item.span)),
            _ => None,
        })
        .collect();
    if aliases.is_empty() {
        return None;
    }
    let mut renamed = program.clone();
    let mut used = UsedNames::default();
    for item in &mut renamed.items {
        used.visit_item(item);
    }
    let mut renames: HashMap<String, String> = HashMap::new();
    for (alias, _) in &aliases {
        if !used.parameters.contains(*alias) || renames.contains_key(*alias) {
            continue;
        }
        let fresh = unused_name(alias, &used.names);
        used.names.insert(fresh.clone());
        renames.insert(alias.to_string(), fresh);
    }
    if renames.is_empty() {
        return None;
    }
    let targets: HashMap<&str, &[String]> = program
        .items
        .iter()
        .filter_map(|item| match &item.node {
            ItemKind::Struct { name, generic_params, .. } | ItemKind::Enum { name, generic_params, .. } => {
                Some((name.as_str(), generic_params.as_slice()))
            }
            _ => None,
        })
        .collect();
    let sees_alias = |name: &str, span: Span| {
        sources.iter().find(|source| source.contains(span)).is_none_or(|source| {
            aliases.iter().any(|(alias, declared)| *alias == name && source.contains(*declared))
                || source.type_imports.iter().any(|import| import.source_name == name)
        })
    };
    for item in &mut renamed.items {
        let mut renamer = Renamer { renames: &renames, active: Vec::new(), values: HashSet::new() };
        // An argument of an impl target is a type parameter when it repeats
        // one of the target's declaration, or names no type in this file.
        if let ItemKind::Impl { for_ty, .. } = &item.node
            && let TypeKind::Named { name: target, .. } = &for_ty.node
        {
            let declared = targets.get(target.rsplit('.').next().unwrap_or(target));
            let mut parameters = impl_generic_parameters(&for_ty.node);
            parameters.retain(|name| {
                declared.is_some_and(|declared| declared.contains(name)) || !sees_alias(name, item.span)
            });
            renamer.enter(&parameters);
        }
        renamer.visit_item(item);
    }
    let spelled = renames.into_iter().map(|(alias, fresh)| (fresh, alias)).collect();
    Some(SeparatedParameters { program: renamed, spelled })
}

/// A name that `names` does not hold, as long as `alias`: string placeholders
/// name type parameters too, and their spans count the literal's characters.
/// Words that messages use (`A`, `I`, `T`) are not taken.
fn unused_name(alias: &str, names: &HashSet<String>) -> String {
    let stem: String = alias.chars().take(alias.chars().count().saturating_sub(1)).collect();
    let uppercase = |range: std::ops::RangeInclusive<char>| range.filter(|c| c.is_uppercase());
    ('B'..='Z')
        .rev()
        .filter(|last| !stem.is_empty() || !matches!(last, 'I' | 'T'))
        .chain(uppercase('Α'..='Ω'))
        .chain(uppercase('А'..='Я'))
        .chain(uppercase('Ā'..='Ž'))
        .chain('一'..='龥')
        .map(|last| format!("{stem}{last}"))
        .find(|fresh| !names.contains(fresh))
        .expect("an unused name exists")
}

/// The expression text of each `{expr}` or `{expr:spec}` placeholder of a
/// string literal, by its position.
fn placeholder_texts(text: &str) -> Vec<std::ops::Range<usize>> {
    let bytes = text.as_bytes();
    let mut found = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        match bytes[at] {
            brace @ (b'{' | b'}') if bytes.get(at + 1) == Some(&brace) => at += 2,
            b'{' => {
                let Some(end) = placeholder_close(bytes, at, b'{', b'}') else {
                    break;
                };
                let (expression, _) = split_placeholder_spec(&text[at + 1..end]);
                found.push(at + 1..at + 1 + expression.len());
                at = end + 1;
            }
            _ => at += 1,
        }
    }
    found
}

fn declared_parameters(node: &ItemKind) -> &[String] {
    match node {
        ItemKind::Fn { generic_params, .. }
        | ItemKind::Struct { generic_params, .. }
        | ItemKind::Trait { generic_params, .. }
        | ItemKind::Enum { generic_params, .. }
        | ItemKind::TypeAlias { generic_params, .. } => generic_params,
        ItemKind::Impl { .. }
        | ItemKind::Import(_)
        | ItemKind::ForeignGlobal { .. }
        | ItemKind::Const { .. } => &[],
    }
}

/// The names of a program: those of its types, items, fields and values,
/// and those that are type parameters of some item.
#[derive(Default)]
struct UsedNames {
    names: HashSet<String>,
    parameters: HashSet<String>,
}

impl MutVisitor for UsedNames {
    fn visit_item(&mut self, item: &mut Item) {
        match &item.node {
            ItemKind::Struct { name, fields, .. } => {
                self.names.insert(name.clone());
                self.names.extend(fields.iter().map(|field| field.name.clone()));
            }
            ItemKind::Trait { name, .. }
            | ItemKind::Enum { name, .. }
            | ItemKind::TypeAlias { name, .. }
            | ItemKind::Fn { name, .. }
            | ItemKind::Const { name, .. }
            | ItemKind::ForeignGlobal { name, .. } => {
                self.names.insert(name.clone());
            }
            ItemKind::Impl { for_ty, .. } => {
                self.parameters.extend(impl_generic_parameters(&for_ty.node));
            }
            ItemKind::Import(_) => {}
        }
        self.parameters.extend(declared_parameters(&item.node).iter().cloned());
        self.names.extend(declared_parameters(&item.node).iter().cloned());
        if let ItemKind::Trait { methods, .. } = &item.node {
            for method in methods {
                self.parameters.extend(method.generic_params.iter().cloned());
                self.names.extend(method.generic_params.iter().cloned());
            }
        }
        walk_item(self, item);
    }

    fn visit_type(&mut self, ty: &mut Type) {
        if let TypeKind::Named { name, .. } = &ty.node {
            self.names.insert(name.clone());
        }
        walk_type(self, ty);
    }

    fn visit_expr(&mut self, expr: &mut Expr) {
        match &expr.node {
            ExprKind::Ident(name) | ExprKind::Field { name, .. } | ExprKind::MethodCall { method: name, .. } => {
                self.names.insert(name.clone());
            }
            ExprKind::StructInit { fields, .. } => {
                self.names.extend(fields.iter().map(|(name, _)| name.clone()));
            }
            ExprKind::Literal(Literal::String(text)) => {
                for range in placeholder_texts(text) {
                    self.names
                        .extend(text[range].split(|c| !is_word_character(c)).map(str::to_string));
                }
            }
            _ => {}
        }
        walk_expr(self, expr);
    }
}

/// The names an item's body and parameters give to values.
#[derive(Default)]
struct ValueNames(HashSet<String>);

impl MutVisitor for ValueNames {
    fn visit_item(&mut self, item: &mut Item) {
        if let ItemKind::Fn { params, .. } = &item.node {
            self.0.extend(params.iter().map(|param| param.name.clone()));
        }
        walk_item(self, item);
    }

    fn visit_stmt(&mut self, stmt: &mut Stmt) {
        match &stmt.node {
            StmtKind::Var { name, .. } | StmtKind::Const { name, .. } => {
                self.0.insert(name.clone());
            }
            StmtKind::For { kind: ForLoop::Each { vars, .. }, .. } => self.0.extend(vars.iter().cloned()),
            _ => {}
        }
        walk_stmt(self, stmt);
    }

    fn visit_expr(&mut self, expr: &mut Expr) {
        if let ExprKind::Closure { params, .. } = &expr.node {
            self.0.extend(params.iter().cloned());
        }
        walk_expr(self, expr);
    }

    fn visit_pattern(&mut self, pattern: &mut Pattern) {
        match &pattern.node {
            PatternKind::Bind(name) | PatternKind::RefBind(name) => {
                self.0.insert(name.clone());
            }
            // An upper-case name binds a value when it names no variant.
            PatternKind::Variant { enum_name: None, variant, sub_patterns } if sub_patterns.is_empty() => {
                self.0.insert(variant.clone());
            }
            _ => {}
        }
        walk_pattern(self, pattern);
    }
}

struct Renamer<'a> {
    renames: &'a HashMap<String, String>,
    /// The type parameters in scope that are renamed.
    active: Vec<String>,
    /// The names of values in the item: in an expression such a name is the
    /// value, not the type parameter.
    values: HashSet<String>,
}

impl Renamer<'_> {
    fn enter(&mut self, parameters: &[String]) {
        self.active
            .extend(parameters.iter().filter(|name| self.renames.contains_key(*name)).cloned());
    }

    fn rename(&self, name: &mut String) {
        if self.active.contains(name) {
            *name = self.renames[name.as_str()].clone();
        }
    }

    /// Whether the token at `index` stands in the brackets of a call's type
    /// arguments (`id[T](x)`), not of an index (`xs[T]`, `fs[T](x)`).
    fn is_type_argument(&self, tokens: &[Token], index: usize) -> bool {
        let close = |from: usize| {
            let mut depth = 1;
            (from..tokens.len()).find(|&at| {
                match tokens[at].kind {
                    TokenKind::LBracket => depth += 1,
                    TokenKind::RBracket => depth -= 1,
                    _ => {}
                }
                depth == 0
            })
        };
        (1..index).any(|open| {
            matches!(tokens[open].kind, TokenKind::LBracket)
                && matches!(&tokens[open - 1].kind, TokenKind::Ident(callee) if !self.values.contains(callee.as_str()))
                && close(open + 1).is_some_and(|end| {
                    end > index && matches!(tokens.get(end + 1).map(|token| &token.kind), Some(TokenKind::LParen))
                })
        })
    }

    /// Rename in the expression text of a placeholder, whose own syntax tree
    /// is built later. A name after a `.` or before a `:` is a field or
    /// method, one before a `=` an argument name; one that the item also
    /// gives to a value is a type only after `as` or among type arguments.
    fn rename_in_text(&self, text: &str) -> String {
        let characters: Vec<char> = text.chars().collect();
        let mut renamed = characters.clone();
        let tokens = Lexer::new(text).tokenize();
        for (index, token) in tokens.iter().enumerate() {
            let before = index.checked_sub(1).map(|index| &tokens[index].kind);
            let after = tokens.get(index + 1).map(|token| &token.kind);
            if let TokenKind::Ident(name) = &token.kind
                && !matches!(before, Some(TokenKind::Dot))
                && !matches!(after, Some(TokenKind::Colon | TokenKind::Eq))
                && (matches!(before, Some(TokenKind::As))
                    || !self.values.contains(name)
                    || self.is_type_argument(&tokens, index))
                && self.active.contains(name)
            {
                let place = token.span.start..token.span.end;
                if characters.get(place.clone()).is_some_and(|spelled| spelled.iter().copied().eq(name.chars())) {
                    renamed.splice(place, self.renames[name.as_str()].chars());
                }
            }
        }
        renamed.into_iter().collect()
    }
}

impl MutVisitor for Renamer<'_> {
    fn visit_item(&mut self, item: &mut Item) {
        let outer = self.active.len();
        let mut values = ValueNames::default();
        values.visit_item(item);
        let outer_values = std::mem::replace(&mut self.values, values.0);
        self.enter(&declared_parameters(&item.node).to_vec());
        if let ItemKind::Trait { methods, attributes, .. } = &mut item.node {
            // Each method has type parameters of its own.
            for method in methods {
                let shared = self.active.len();
                self.enter(&method.generic_params);
                for ty in method.params.iter_mut().chain(std::iter::once(&mut method.return_ty)) {
                    self.visit_type(ty);
                }
                for attribute in &mut method.attributes {
                    self.visit_attribute(attribute);
                }
                for name in &mut method.generic_params {
                    self.rename(name);
                }
                self.active.truncate(shared);
            }
            for attribute in attributes {
                self.visit_attribute(attribute);
            }
        } else {
            walk_item(self, item);
        }
        match &mut item.node {
            ItemKind::Fn { generic_params, .. }
            | ItemKind::Struct { generic_params, .. }
            | ItemKind::Trait { generic_params, .. }
            | ItemKind::Enum { generic_params, .. }
            | ItemKind::TypeAlias { generic_params, .. } => {
                for name in generic_params {
                    self.rename(name);
                }
            }
            ItemKind::Impl { .. } | ItemKind::Import(_) | ItemKind::ForeignGlobal { .. } | ItemKind::Const { .. } => {}
        }
        self.active.truncate(outer);
        self.values = outer_values;
    }

    fn visit_type(&mut self, ty: &mut Type) {
        if let TypeKind::Named { name, type_args } = &mut ty.node
            && type_args.is_empty()
        {
            self.rename(name);
        }
        walk_type(self, ty);
    }

    fn visit_expr(&mut self, expr: &mut Expr) {
        // `T.from_json(text)` calls through a type parameter.
        if let ExprKind::MethodCall { object, .. } | ExprKind::Field { object, .. } = &mut expr.node
            && let ExprKind::Ident(name) = &mut object.node
            && !self.values.contains(name)
        {
            self.rename(name);
        }
        if let ExprKind::Literal(Literal::String(text)) = &mut expr.node
            && !self.active.is_empty()
        {
            // The new names are as long as the old ones: positions hold.
            let mut renamed = String::with_capacity(text.len());
            let mut done = 0;
            for range in placeholder_texts(text) {
                renamed.push_str(&text[done..range.start]);
                renamed.push_str(&self.rename_in_text(&text[range.clone()]));
                done = range.end;
            }
            renamed.push_str(&text[done..]);
            *text = renamed;
        }
        walk_expr(self, expr);
    }

    fn visit_attribute(&mut self, attribute: &mut Attribute) {
        for argument in &mut attribute.args {
            match argument {
                // `@bound(T, AsRef[T])`, written by the parser for `[T: ..]`.
                AttrArg::Positional(AttrVal::Str(text)) if attribute.name == "bound" => {
                    *text = replace_words(text, |word| {
                        self.renames.get(word).filter(|_| self.active.iter().any(|name| name == word))
                    });
                }
                // `@contiguous_elements(element=T, ..)`.
                AttrArg::KeyValue(key, AttrVal::Ident(name))
                    if attribute.name == "contiguous_elements" && key == "element" =>
                {
                    self.rename(name);
                }
                _ => {}
            }
        }
    }
}
