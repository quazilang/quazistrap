// Quazi Programming Language
// Copyright (c) 2026 quazilang
// SPDX-License-Identifier: 0BSD

//! Keep type parameters apart from declared types of the same name.
//!
//! Aliases share one table, so a program's `type T = i64;` was taken for the
//! `T` of every generic declaration whose signature is read outside its own
//! scope (`Array.new()` returned `Array[i64]`, plan C20hm). A `struct T` was
//! taken for the parameter in turn: `U = T` beside `T = i64` substituted to
//! `i64`, so the value was never destroyed, and `T = &T` had no end (plan
//! C20kk). A type parameter is a name of its item only: renaming it there
//! changes no meaning.
use super::*;
use crate::parser::ast::{AttrArg, AttrVal, ForIter, ForLoop, Literal, Pattern, PatternKind, Type};
use crate::parser::format::{parse_inline_format_expr, placeholder_close, split_placeholder_spec};
use crate::parser::visit::{MutVisitor, walk_block, walk_expr, walk_item, walk_pattern, walk_stmt, walk_type};

/// A program whose type parameters share no name with a declared type.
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

/// The name of the type or trait that `node` declares.
fn declared_type_name(node: &ItemKind) -> Option<&str> {
    match node {
        ItemKind::Struct { name, .. }
        | ItemKind::Enum { name, .. }
        | ItemKind::Trait { name, .. }
        | ItemKind::TypeAlias { name, .. } => Some(name),
        ItemKind::Fn { .. }
        | ItemKind::Impl { .. }
        | ItemKind::Import(_)
        | ItemKind::ForeignGlobal { .. }
        | ItemKind::Const { .. } => None,
    }
}

/// Whether some item gives a type parameter a name of `types`. An argument of
/// an impl target may be a parameter named like one of `aliases`; one named
/// like another type is the type, unless the target's declaration repeats it.
fn repeats_type_name(items: &[Item], types: &HashSet<&str>, aliases: &HashSet<&str>) -> bool {
    let repeats = |names: &[String], types: &HashSet<&str>| names.iter().any(|name| types.contains(name.as_str()));
    items.iter().any(|item| {
        repeats(declared_parameters(&item.node), types)
            || match &item.node {
                ItemKind::Impl { for_ty, methods, .. } => {
                    let built_in = matches!(&for_ty.node, TypeKind::Named { name, .. } if name == "Option" || name == "Result");
                    repeats(&impl_generic_parameters(&for_ty.node), if built_in { types } else { aliases })
                        || repeats_type_name(methods, types, aliases)
                }
                ItemKind::Trait { methods, .. } => methods.iter().any(|method| repeats(&method.generic_params, types)),
                _ => false,
            }
    })
}

/// Rename the type parameters that share the name of a declared type; `None`
/// when there is none. `sources` tells which files see an alias.
pub(crate) fn separate_type_parameters(program: &Program, sources: &[SourceFile]) -> Option<SeparatedParameters> {
    let types: HashSet<&str> = program.items.iter().filter_map(|item| declared_type_name(&item.node)).collect();
    let aliases: HashSet<&str> = program
        .items
        .iter()
        .filter(|item| matches!(item.node, ItemKind::TypeAlias { .. }))
        .filter_map(|item| declared_type_name(&item.node))
        .collect();
    if !repeats_type_name(&program.items, &types, &aliases) {
        return None;
    }
    let mut renamed = program.clone();
    let mut used = UsedNames::default();
    for item in &mut renamed.items {
        used.visit_item(item);
    }
    let mut repeated: Vec<&str> = types.iter().copied().filter(|name| used.parameters.contains(*name)).collect();
    repeated.sort_unstable();
    let mut renames: HashMap<String, String> = HashMap::new();
    for name in repeated {
        let fresh = unused_name(name, &used.names);
        used.names.insert(fresh.clone());
        renames.insert(name.to_string(), fresh);
    }
    // `Option` and `Result` are built in: no item declares them.
    let built_in = [("Option", vec!["T".to_string()]), ("Result", vec!["T".to_string(), "E".to_string()])];
    let targets: HashMap<&str, &[String]> = (built_in.iter().map(|(name, parameters)| (*name, parameters.as_slice())))
        .chain(program.items.iter().filter_map(|item| match &item.node {
            ItemKind::Struct { name, generic_params, .. } | ItemKind::Enum { name, generic_params, .. } => {
                Some((name.as_str(), generic_params.as_slice()))
            }
            _ => None,
        }))
        .collect();
    // A struct, an enum or a trait is that type in every impl target that does
    // not repeat it as a parameter; an alias or a private type only where the
    // file sees it.
    let public: HashSet<&str> = program
        .items
        .iter()
        .filter(|item| {
            matches!(
                item.node,
                ItemKind::Struct { public: true, .. } | ItemKind::Enum { public: true, .. } | ItemKind::Trait { public: true, .. }
            )
        })
        .filter_map(|item| declared_type_name(&item.node))
        .collect();
    let sees_type = |name: &str, span: Span| {
        public.contains(name)
            || sources.iter().find(|source| source.contains(span)).is_none_or(|source| {
                program
                    .items
                    .iter()
                    .any(|item| declared_type_name(&item.node) == Some(name) && source.contains(item.span))
                    || source.type_imports.iter().any(|import| import.source_name == name)
            })
    };
    for item in &mut renamed.items {
        let mut renamer = Renamer { renames: &renames, active: Vec::new(), values: Vec::new(), variants: &used.variants, places: Vec::new() };
        // An argument of an impl target is a type parameter when it repeats
        // one of the target's declaration, or names no type in this file.
        if let ItemKind::Impl { for_ty, .. } = &item.node
            && let TypeKind::Named { name: target, .. } = &for_ty.node
        {
            let declared = targets.get(target.rsplit('.').next().unwrap_or(target));
            let mut parameters = impl_generic_parameters(&for_ty.node);
            parameters.retain(|name| {
                declared.is_some_and(|declared| declared.contains(name)) || !sees_type(name, item.span)
            });
            renamer.enter(&parameters);
        }
        renamer.visit_item(item);
    }
    let spelled = renames.into_iter().map(|(name, fresh)| (fresh, name)).collect();
    Some(SeparatedParameters { program: renamed, spelled })
}

/// A name that `names` does not hold, as long as `name`: string placeholders
/// name type parameters too, and their spans count the literal's characters.
/// Words that messages use (`A`, `I`, `T`) are not taken.
fn unused_name(name: &str, names: &HashSet<String>) -> String {
    let stem: String = name.chars().take(name.chars().count().saturating_sub(1)).collect();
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
    variants: HashSet<String>,
}

impl MutVisitor for UsedNames {
    fn visit_item(&mut self, item: &mut Item) {
        match &item.node {
            ItemKind::Struct { name, fields, .. } => {
                self.names.insert(name.clone());
                self.names.extend(fields.iter().map(|field| field.name.clone()));
            }
            ItemKind::Enum { name, variants, .. } => {
                self.names.insert(name.clone());
                self.names.extend(variants.iter().map(|variant| variant.name.clone()));
                self.variants.extend(variants.iter().map(|variant| variant.name.clone()));
            }
            ItemKind::Fn { name, params, .. } => {
                self.names.insert(name.clone());
                self.names.extend(params.iter().map(|param| param.name.clone()));
            }
            ItemKind::Trait { name, methods, .. } => {
                self.names.insert(name.clone());
                for method in methods {
                    self.names.insert(method.name.clone());
                    self.names.extend(method.param_names.iter().cloned());
                }
            }
            ItemKind::TypeAlias { name, .. }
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
            ExprKind::Closure { params, .. } => self.names.extend(params.iter().cloned()),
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

    fn visit_stmt(&mut self, stmt: &mut Stmt) {
        match &stmt.node {
            StmtKind::Var { name, .. } | StmtKind::Const { name, .. } => {
                self.names.insert(name.clone());
            }
            StmtKind::For { kind: ForLoop::Each { vars, .. }, .. } => self.names.extend(vars.iter().cloned()),
            _ => {}
        }
        walk_stmt(self, stmt);
    }

    fn visit_pattern(&mut self, pattern: &mut Pattern) {
        match &pattern.node {
            PatternKind::Bind(name) | PatternKind::RefBind(name) | PatternKind::Variant { variant: name, .. } => {
                self.names.insert(name.clone());
            }
            _ => {}
        }
        walk_pattern(self, pattern);
    }
}

/// The names that `pattern` binds. An upper-case name without payload binds a
/// value only when it names none of `variants`.
fn bound_names(pattern: &Pattern, variants: &HashSet<String>, names: &mut Vec<String>) {
    match &pattern.node {
        PatternKind::Bind(name) | PatternKind::RefBind(name) => names.push(name.clone()),
        PatternKind::Variant { enum_name: None, variant, sub_patterns } if sub_patterns.is_empty() => {
            if !variants.contains(variant) {
                names.push(variant.clone());
            }
        }
        PatternKind::Variant { sub_patterns, .. } => {
            sub_patterns.iter().for_each(|inner| bound_names(inner, variants, names));
        }
        PatternKind::Struct { fields, .. } => {
            fields.iter().for_each(|(_, inner)| bound_names(inner, variants, names));
        }
        PatternKind::Wildcard | PatternKind::Literal(_) => {}
    }
}

struct Renamer<'a> {
    renames: &'a HashMap<String, String>,
    /// The type parameters in scope that are renamed.
    active: Vec<String>,
    /// The names of the values in scope, innermost last: in an expression
    /// such a name is the value, not the type parameter.
    values: Vec<String>,
    /// The variant names of the program's enums.
    variants: &'a HashSet<String>,
    /// Where the source names a renamed parameter, as far as it is told.
    places: Vec<usize>,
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

    fn is_value(&self, name: &str) -> bool {
        self.values.iter().any(|value| value == name)
    }

    /// The characters of the string literal `text` at which a placeholder
    /// names a renamed parameter. Its expression is parsed again later, from
    /// the text.
    fn places_in_text(&self, text: &str) -> Vec<usize> {
        let mut places = Vec::new();
        for range in placeholder_texts(text) {
            let expression = &text[range.clone()];
            if !expression.split(|c| !is_word_character(c)).any(|word| self.active.iter().any(|name| name == word)) {
                continue;
            }
            let start = text[..range.start].chars().count();
            let span = Span::new(1, 1, start, start + expression.chars().count());
            if let Some(mut parsed) = parse_inline_format_expr(expression, span) {
                let mut renamer = Renamer {
                    renames: self.renames,
                    active: self.active.clone(),
                    values: self.values.clone(),
                    variants: self.variants,
                    places: Vec::new(),
                };
                renamer.visit_expr(&mut parsed);
                places.append(&mut renamer.places);
            }
        }
        places
    }

    /// Rename the parameters that the placeholders of the literal `text` at
    /// `span` name. The new names are as long as the old ones: positions hold.
    fn rename_in_text(&mut self, text: &mut String, span: Span) {
        let mut characters: Vec<char> = text.chars().collect();
        // The span of a literal with escapes counts more characters.
        let exact = span.end.saturating_sub(span.start) == characters.len() + 2;
        for place in self.places_in_text(text) {
            let length = characters[place..].iter().take_while(|c| is_word_character(**c)).count();
            let name: String = characters[place..place + length].iter().collect();
            if let Some(fresh) = self.renames.get(&name).filter(|_| self.active.contains(&name)) {
                characters.splice(place..place + length, fresh.chars());
                if exact {
                    self.places.push(span.start + 1 + place);
                }
            }
        }
        *text = characters.into_iter().collect();
    }
}

impl MutVisitor for Renamer<'_> {
    fn visit_item(&mut self, item: &mut Item) {
        let outer = self.active.len();
        let values = match &item.node {
            ItemKind::Fn { params, .. } => params.iter().map(|param| param.name.clone()).collect(),
            _ => Vec::new(),
        };
        let outer_values = std::mem::replace(&mut self.values, values);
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
            // `impl V for Pair[K, V]` implements the trait `V`.
            let implemented = match &item.node {
                ItemKind::Impl { trait_ty: Some(Type { node: TypeKind::Named { name, .. }, .. }), .. } => Some(name.clone()),
                _ => None,
            };
            walk_item(self, item);
            if let ItemKind::Impl { trait_ty: Some(Type { node: TypeKind::Named { name, .. }, .. }), .. } = &mut item.node
                && let Some(implemented) = implemented
            {
                *name = implemented;
            }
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
            && self.active.contains(name)
        {
            self.places.push(ty.span.start);
            self.rename(name);
        }
        walk_type(self, ty);
    }

    fn visit_block(&mut self, block: &mut Block) {
        let outer = self.values.len();
        walk_block(self, block);
        self.values.truncate(outer);
    }

    fn visit_stmt(&mut self, stmt: &mut Stmt) {
        let outer = self.values.len();
        match &mut stmt.node {
            StmtKind::For { kind: ForLoop::Each { vars, iter, .. }, body } => {
                match iter {
                    ForIter::Range { start, end, .. } => {
                        self.visit_expr(start);
                        self.visit_expr(end);
                    }
                    ForIter::Iter(expr) => self.visit_expr(expr),
                }
                self.values.extend(vars.iter().cloned());
                self.visit_block(body);
                self.values.truncate(outer);
            }
            StmtKind::For { .. } => {
                walk_stmt(self, stmt);
                self.values.truncate(outer);
            }
            _ => walk_stmt(self, stmt),
        }
        if let StmtKind::Var { name, .. } | StmtKind::Const { name, .. } = &stmt.node {
            self.values.push(name.clone());
        }
    }

    fn visit_expr(&mut self, expr: &mut Expr) {
        // `T.from_json(text)` calls through a type parameter.
        if let ExprKind::MethodCall { object, .. } = &mut expr.node
            && let ExprKind::Ident(name) = &mut object.node
            && !self.is_value(name)
            && self.active.contains(name)
        {
            self.places.push(object.span.start);
            self.rename(name);
        }
        let outer = self.values.len();
        match &mut expr.node {
            ExprKind::Closure { params, body, .. } => {
                self.values.extend(params.iter().cloned());
                self.visit_expr(body);
                self.values.truncate(outer);
                return;
            }
            ExprKind::Match { scrutinee, arms } => {
                self.visit_expr(scrutinee);
                for arm in arms {
                    bound_names(&arm.pattern, self.variants, &mut self.values);
                    self.visit_pattern(&mut arm.pattern);
                    if let Some(guard) = &mut arm.guard {
                        self.visit_expr(guard);
                    }
                    self.visit_expr(&mut arm.expr);
                    self.values.truncate(outer);
                }
                return;
            }
            _ => {}
        }
        if let ExprKind::Literal(Literal::String(text)) = &mut expr.node
            && !self.active.is_empty()
        {
            self.rename_in_text(text, expr.span);
        }
        walk_expr(self, expr);
    }

    fn visit_attribute(&mut self, attribute: &mut Attribute) {
        for (index, argument) in attribute.args.iter_mut().enumerate() {
            match argument {
                // `@bound(T, AsRef[T])`, written by the parser for `[T: ..]`.
                // The bound itself is a trait, also in `[E: E]`.
                AttrArg::Positional(AttrVal::Str(text)) if attribute.name == "bound" => {
                    let kept = if index == 0 { 0 } else { text.find('[').unwrap_or(text.len()) };
                    let (bound, arguments) = text.split_at(kept);
                    *text = bound.to_string()
                        + &replace_words(arguments, |word| {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexer::Lexer;
    use crate::parser::Parser;

    fn separated(source: &str) -> Option<SeparatedParameters> {
        let program = Parser::new(Lexer::new(source).tokenize()).parse().expect("the program parses");
        separate_type_parameters(&program, &[])
    }

    fn function<'a>(program: &'a Program, wanted: &str) -> (&'a [String], Vec<String>) {
        program
            .items
            .iter()
            .find_map(|item| match &item.node {
                ItemKind::Fn { name, generic_params, params, .. } if name == wanted => {
                    Some((generic_params.as_slice(), params.iter().map(|param| param.ty.node.to_string()).collect()))
                }
                _ => None,
            })
            .expect("the function exists")
    }

    /// Plan C20kk: `U = T` (the struct) beside `T = i64` substituted to
    /// `i64`, and `T = &T` had no end.
    #[test]
    fn a_struct_and_a_parameter_of_one_name_are_apart() {
        let source = "struct T { n: i64 }\nenum E { A, B }\nfn two[T, U](x: T, y: U, z: &T) void {}\nfn main() void { two(1, T { n: 1 }, &1); }\n";
        let renamed = separated(source).expect("`T` is renamed").program;
        let (parameters, types) = function(&renamed, "two");
        assert_ne!(parameters[0], "T");
        assert_eq!(parameters[1], "U");
        assert_eq!(types, [parameters[0].clone(), "U".to_string(), format!("&{}", parameters[0])]);
    }

    #[test]
    fn a_bound_keeps_naming_its_trait() {
        let source = "trait E { fn name(self: &Self) i64; }\nfn call[E: E](x: &E) i64 { ret x.name(); }\nfn main() void {}\n";
        let renamed = separated(source).expect("`E` is renamed").program;
        let (parameters, _) = function(&renamed, "call");
        let bounds = renamed.items.iter().find_map(|item| match &item.node {
            ItemKind::Fn { name, attributes, .. } if name == "call" => Some(bound_attributes(attributes)),
            _ => None,
        });
        assert_eq!(bounds, Some(vec![(parameters[0].clone(), "E".to_string())]));
    }

    #[test]
    fn a_concrete_impl_target_is_no_parameter() {
        let source = "struct Holder[X] { v: X }\nstruct Item { n: i64 }\nimpl Holder[Item] { fn n(self: &Holder[Item]) i64 { ret self.v.n; } }\nfn main() void {}\n";
        assert!(separated(source).is_none());
    }
}
