// Quazi Programming Language
// Copyright (c) 2026 quazilang
// SPDX-License-Identifier: 0BSD

use std::collections::{BTreeSet, HashSet};


use super::*;

impl Analyzer {
    pub(super) fn extract_field_chain(expr: &Expr) -> Option<(String, Vec<String>)> {
        match &expr.node {
            ExprKind::Ident(name) => Some((name.clone(), vec![])),
            ExprKind::Field { object, name } => {
                let (base, mut path) = Self::extract_field_chain(object)?;
                path.push(name.clone());
                Some((base, path))
            }
            _ => None,
        }
    }

    /// A known result is foldable only when discarding its evaluation is safe.
    /// Calls, mutation, memory projections, allocation and trapping arithmetic
    /// keep their executed operands, including under absorbing identities.
    pub(super) fn can_elide_expression(&self, expr: &Expr) -> bool {
        // A literal-only expression has its exact value.
        if crate::evaluation::literal_operand_value(expr).is_some() {
            return true;
        }
        match &expr.node {
            ExprKind::Literal(_) => true,
            ExprKind::Ident(name) => self.resolve_bare_foreign_global_name(name).is_none(),
            ExprKind::Group(inner) => self.can_elide_expression(inner),
            // `((a - b) as i64) * 0` still subtracts.
            ExprKind::Cast { expr: inner, .. } => self.can_elide_operand(inner),
            ExprKind::Unary {
                op: UnaryOpKind::Neg | UnaryOpKind::Not,
                expr: inner,
            } => self.can_elide_operand(inner),
            ExprKind::Binary { op, left, right } => {
                let safe_operation = if matches!(op, BinOpKind::Div | BinOpKind::Mod) {
                    self.latest_annotation(right.span)
                        .and_then(|annotation| annotation.const_value.as_ref())
                        .is_some_and(|value| matches!(value, ConstValue::Int(divisor) if *divisor != 0 && *divisor != -1))
                } else {
                    true
                };
                safe_operation && self.can_elide_operand(left) && self.can_elide_operand(right)
            }
            // `module.CONST`: the value is known and reading it has no effect.
            ExprKind::Field { object, name } => {
                self.is_module_import_receiver(object)
                    && self
                        .resolve_module_method(object, name)
                        .and_then(|resolved| self.resolve_symbol(&resolved))
                        .is_some_and(|symbol| {
                            symbol.attributes.iter().any(|attribute| attribute == "module_const")
                        })
            }
            _ => false,
        }
    }

    /// Whether an operand of an expression with a known result may be dropped.
    /// Arithmetic on integers whose own result is unknown panics when it
    /// overflows: `(a - b) * 0` still subtracts.
    fn can_elide_operand(&self, operand: &Expr) -> bool {
        let mut inner = operand;
        while let ExprKind::Group(grouped) = &inner.node {
            inner = grouped;
        }
        // An annotated constant was found free of effects already.
        if self.latest_annotation(inner.span).is_some_and(|annotation| annotation.const_value.is_some()) {
            return true;
        }
        let arithmetic = matches!(
            &inner.node,
            ExprKind::Unary { op: UnaryOpKind::Neg, .. }
                | ExprKind::Binary {
                    op: BinOpKind::Add
                        | BinOpKind::Sub
                        | BinOpKind::Mul
                        | BinOpKind::Div
                        | BinOpKind::Mod
                        | BinOpKind::Pow,
                    ..
                }
        );
        let cannot_trap =
            |annotation: &ExprAnnotation| matches!(annotation.ty, Some(TypeKind::Float32 | TypeKind::Float64));
        self.can_elide_expression(operand)
            && (!arithmetic
                || crate::evaluation::literal_operand_value(inner).is_some()
                || self.latest_annotation(inner.span).is_some_and(cannot_trap))
    }

    pub(super) fn check_math_identities(
        &mut self,
        span: Span,
        op: &BinOpKind,
        left: &ExprEval,
        right: &ExprEval,
    ) -> Option<ConstValue> {
        let integer_operands = [&left.ty, &right.ty].into_iter().all(|ty| {
            ty.as_ref().is_some_and(|ty| {
                Self::is_integer(&Self::autoderef_type(self.resolve_type_aliases(ty)))
            })
        });
        // Absorbing elements may determine the result, but do not authorize
        // dropping effects. Annotation publication checks elision separately.
        let absorbed: Option<(ConstValue, &str)> = match (op, &left.const_value, &right.const_value)
        {
            (BinOpKind::Mul, _, Some(ConstValue::Int(0)))
            | (BinOpKind::Mul, Some(ConstValue::Int(0)), _)
                if integer_operands =>
            {
                Some((ConstValue::Int(0), "x * 0 = 0"))
            }
            // IEEE multiplication by zero is not absorbing: NaN/infinity
            // and signed zero require the actual floating operation.
            (BinOpKind::AndAnd, _, Some(ConstValue::Bool(false)))
            | (BinOpKind::AndAnd, Some(ConstValue::Bool(false)), _) => {
                Some((ConstValue::Bool(false), "x && false = false"))
            }
            (BinOpKind::OrOr, _, Some(ConstValue::Bool(true)))
            | (BinOpKind::OrOr, Some(ConstValue::Bool(true)), _) => {
                Some((ConstValue::Bool(true), "x || true = true"))
            }
            _ => None,
        };

        if let Some((val, desc)) = absorbed {
            self.math_optimizations.push(MathOptimization {
                span,
                description: desc.to_string(),
                result_value: Some(val.clone()),
            });
            // Return the folded value so ExprAnnotation.const_value carries it.
            return Some(val);
        }

        // Identity elements: result equals the non-constant operand — emit suggestion only.
        let identity_desc: Option<&str> = match (op, &left.const_value, &right.const_value) {
            (BinOpKind::Add, _, Some(ConstValue::Int(0)))
            | (BinOpKind::Add, Some(ConstValue::Int(0)), _) => Some("x + 0 = x"),
            (BinOpKind::Sub, _, Some(ConstValue::Int(0))) => Some("x - 0 = x"),
            (BinOpKind::Add, _, Some(ConstValue::Float(f))) if *f == 0.0 => Some("x + 0.0 = x"),
            (BinOpKind::Add, Some(ConstValue::Float(f)), _) if *f == 0.0 => Some("0.0 + x = x"),
            (BinOpKind::Sub, _, Some(ConstValue::Float(f))) if *f == 0.0 => Some("x - 0.0 = x"),
            (BinOpKind::Mul, _, Some(ConstValue::Int(1)))
            | (BinOpKind::Mul, Some(ConstValue::Int(1)), _) => Some("x * 1 = x"),
            (BinOpKind::Div, _, Some(ConstValue::Int(1))) => Some("x / 1 = x"),
            (BinOpKind::Mul, _, Some(ConstValue::Float(f))) if *f == 1.0 => Some("x * 1.0 = x"),
            (BinOpKind::Mul, Some(ConstValue::Float(f)), _) if *f == 1.0 => Some("1.0 * x = x"),
            (BinOpKind::Div, _, Some(ConstValue::Float(f))) if *f == 1.0 => Some("x / 1.0 = x"),
            (BinOpKind::AndAnd, _, Some(ConstValue::Bool(true)))
            | (BinOpKind::AndAnd, Some(ConstValue::Bool(true)), _) => Some("x && true = x"),
            (BinOpKind::OrOr, _, Some(ConstValue::Bool(false)))
            | (BinOpKind::OrOr, Some(ConstValue::Bool(false)), _) => Some("x || false = x"),
            _ => None,
        };

        if let Some(desc) = identity_desc {
            self.math_optimizations.push(MathOptimization {
                span,
                description: desc.to_string(),
                result_value: None,
            });
        }

        None
    }

    pub(super) fn run_lazy_import_pass(
        &mut self,
        checkpoint: &mut impl FnMut() -> Result<(), crate::cancel::Cancelled>,
    ) -> Result<(), crate::cancel::Cancelled> {
        let accesses = self.lazy_import_accesses.clone();

        for (local_name, paths) in &accesses {
            checkpoint()?;
            let sym = match self.resolve_symbol(local_name) {
                Some(s) if s.is_import => s,
                _ => continue,
            };

            let import_path = sym.import_path.as_deref().unwrap_or(local_name).to_string();
            // Direct uses of the module itself (`fs.mkdir(...)`) need the
            // whole import, whatever deeper paths are also accessed.
            if paths.contains(&import_path) {
                continue;
            }

            // Sorted module paths sharing a dotted prefix are contiguous. A
            // path therefore has a deeper descendant exactly when its next
            // neighbour begins with `path.`; this avoids comparing every
            // access with every other access.
            let mut paths_vec = Vec::with_capacity(paths.len());
            for path in paths {
                checkpoint()?;
                paths_vec.push(path.clone());
            }
            paths_vec.sort();
            let mut deepest = Vec::with_capacity(paths_vec.len());
            for (index, path) in paths_vec.iter().enumerate() {
                checkpoint()?;
                let has_deeper_neighbour = paths_vec
                    .get(index + 1)
                    .is_some_and(|next| next.starts_with(&format!("{}.", path)));
                if !has_deeper_neighbour {
                    deepest.push(path.clone());
                }
            }

            // Only emit when the accessed paths are strictly deeper than the import itself.
            let narrower: Vec<String> = deepest
                .into_iter()
                .filter(|p| p.len() > import_path.len())
                .collect();

            if narrower.is_empty() {
                continue;
            }

            let suggested: Vec<String> =
                narrower.iter().map(|p| format!("import {};", p)).collect();

            self.push_suggestion(
                Some(sym.span),
                format!(
                    "lazy import: '{}' only accesses [{}]; consider narrowing",
                    import_path,
                    narrower.join(", ")
                ),
            );

            self.lazy_import_hints.push(LazyImportHint {
                import_span: sym.span,
                broad_path: import_path,
                accessed_subpaths: narrower,
                suggested_imports: suggested,
            });
        }
        Ok(())
    }

    pub(super) fn run_tree_shake_pass(
        &mut self,
        program: &Program,
        checkpoint: &mut impl FnMut() -> Result<(), crate::cancel::Cancelled>,
    ) -> Result<(), crate::cancel::Cancelled> {
        // Collect all locally-defined function names.
        let mut all_fns = BTreeSet::new();
        for item in &program.items {
            checkpoint()?;
            if let ItemKind::Fn { name, .. } = &item.node {
                all_fns.insert(name.clone());
            }
        }

        // Library mode: no main → can't determine reachability, skip.
        if !all_fns.contains("main") {
            return Ok(());
        }

        // BFS from main using Call edges.
        let mut reachable: BTreeSet<String> = BTreeSet::new();
        reachable.insert("main".to_string());
        let mut queue: Vec<String> = vec!["main".to_string()];
        // Functions that compile-time evaluation ran are used (D-032).
        for name in &self.compile_time_functions {
            if all_fns.contains(name) && reachable.insert(name.clone()) {
                queue.push(name.clone());
            }
        }

        while let Some(fn_name) = queue.pop() {
            checkpoint()?;
            if let Some(targets) = self.call_dependencies.get(&fn_name) {
                for to in targets {
                    checkpoint()?;
                    if all_fns.contains(to) && reachable.insert(to.clone()) {
                        queue.push(to.clone());
                    }
                }
            }
        }

        // Warn on functions that are called but not reachable from main
        // (i.e., called only by other dead functions).
        // Functions with zero callers are already caught by "unused function".
        let global_scope = self
            .scopes
            .first()
            .expect("global scope must exist")
            .clone();

        for fn_name in all_fns.difference(&reachable) {
            checkpoint()?;
            let is_called_by_someone = self.called_functions.contains(fn_name);
            if is_called_by_someone && let Some(sym) = global_scope.get(fn_name) {
                self.push_warning_with_suggestion(
                    sym.span,
                    "W07",
                    format!(
                        "dead function '{}': only reachable from dead code, never from main",
                        fn_name
                    ),
                    format!("remove '{}' or make it reachable from main", fn_name),
                );
            }
            self.unreachable_functions.insert(fn_name.clone());
        }
        Ok(())
    }

    pub(super) fn run_inline_candidate_pass(
        &mut self,
        program: &Program,
        checkpoint: &mut impl FnMut() -> Result<(), crate::cancel::Cancelled>,
    ) -> Result<(), crate::cancel::Cancelled> {
        for item in &program.items {
            checkpoint()?;
            // Skip @cfg-disabled items.
            let attrs = match &item.node {
                ItemKind::Fn { attributes, .. } => Some(attributes),
                _ => None,
            };
            if let Some(attrs) = attrs
                && !super::item_should_include(attrs)
            {
                continue;
            }
            match &item.node {
                ItemKind::Fn {
                    name,
                    body: Some(body),
                    attributes,
                    ..
                } => {
                    self.maybe_add_inline_candidate(name, body, attributes, item.span, checkpoint)?;
                }
                ItemKind::Impl {
                    for_ty, methods, ..
                } => {
                    let type_name = crate::semantic::declare::type_kind_base_name(&for_ty.node);
                    for method in methods {
                        checkpoint()?;
                        if let ItemKind::Fn {
                            name,
                            body: Some(body),
                            attributes,
                            ..
                        } = &method.node
                        {
                            let mangled = format!("{}.{}", type_name, name);
                            self.maybe_add_inline_candidate(
                                &mangled,
                                body,
                                attributes,
                                method.span,
                                checkpoint,
                            )?;
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    pub(super) fn maybe_add_inline_candidate(
        &mut self,
        name: &str,
        body: &Block,
        attributes: &[Attribute],
        span: Span,
        checkpoint: &mut impl FnMut() -> Result<(), crate::cancel::Cancelled>,
    ) -> Result<(), crate::cancel::Cancelled> {
        if name == "main" || attributes.iter().any(|attribute| attribute.name == "test") {
            return Ok(());
        }
        // A target-specific copy must stay a call: the QZI selects the body
        // of the caller's target by name.
        if super::target_views::declared_targets(attributes).is_some() {
            return Ok(());
        }

        if attributes
            .iter()
            .any(|a| matches!(a.name.as_str(), "syscall" | "api"))
        {
            return Ok(());
        }

        let inline_hint = attributes.iter().any(|a| a.name == "inline");
        if self.is_recursive(name, checkpoint)? {
            return Ok(());
        }

        let is_small = self.is_small_inline_body(body);
        let (is_hot, call_count, called_from_main) = self.is_hot_call_target(name);

        if !inline_hint && (!is_small || !is_hot) {
            return Ok(());
        }
        let reason = if inline_hint {
            "inline attribute".to_string()
        } else {
            let mut parts = Vec::new();
            parts.push("small body".to_string());
            if called_from_main {
                parts.push("direct main call".to_string());
            } else {
                parts.push(format!(
                    "{} call{}",
                    call_count,
                    if call_count == 1 { "" } else { "s" }
                ));
            }
            parts.join(", ")
        };

        let candidate = InlineCandidate {
            name: name.to_string(),
            span,
            reason,
        };
        self.inline_candidates.push(candidate.clone());
        Ok(())
    }

    fn is_small_inline_body(&self, body: &Block) -> bool {
        if body.stmts.len() > 2 {
            return false;
        }

        !body.stmts.iter().any(|stmt| {
            match &stmt.node {
                StmtKind::If { .. }
                | StmtKind::For { .. }
                | StmtKind::UnsafeBlock { .. }
                | StmtKind::CfgBlock { .. } => true,
                // match expressions compile to conditional jumps that are not
                // remapped by the inline pass — exclude them from inlining.
                StmtKind::Return(Some(expr)) | StmtKind::ExprStmt(expr) => {
                    matches!(expr.node, ExprKind::Match { .. })
                }
                _ => false,
            }
        })
    }

    fn is_recursive(
        &self,
        name: &str,
        checkpoint: &mut impl FnMut() -> Result<(), crate::cancel::Cancelled>,
    ) -> Result<bool, crate::cancel::Cancelled> {
        let mut stack = vec![name.to_string()];
        let mut visited: HashSet<String> = HashSet::new();

        while let Some(current) = stack.pop() {
            checkpoint()?;
            if !visited.insert(current.clone()) {
                continue;
            }
            if let Some(targets) = self.call_dependencies.get(&current) {
                for to in targets {
                    checkpoint()?;
                    if to == name {
                        return Ok(true);
                    }
                    stack.push(to.clone());
                }
            }
        }

        Ok(false)
    }

    fn is_hot_call_target(&self, name: &str) -> (bool, usize, bool) {
        let call_count = self.call_counts.get(name).copied().unwrap_or(0);
        let called_from_main = self
            .call_dependencies
            .get("main")
            .is_some_and(|targets| targets.contains(name));
        let hot = call_count >= 1;
        (hot, call_count, called_from_main)
    }

    pub(super) fn run_import_optimization_pass(&mut self) {
        // Unused imports are already reported per-import via W03 warnings.
        // No additional aggregate suggestion needed.
    }

    /// Whether partial payload patterns of one variant together cover its
    /// payload: all are nested variant patterns at the same position whose
    /// arms exhaust that enum (recursively, to a bounded depth).
    fn payloads_cover(&self, payloads: &[PayloadCoverage], depth: usize) -> bool {
        if depth > 16 {
            return false;
        }
        let mut position = None;
        let mut enum_name = None;
        let mut arms = Vec::new();
        for payload in payloads {
            let PayloadCoverage::Nested {
                position: at,
                enum_name: name,
                arm,
            } = payload
            else {
                return false;
            };
            if position.is_some_and(|p| p != *at) || enum_name.is_some_and(|n: &String| n != name) {
                return false;
            }
            position = Some(*at);
            enum_name = Some(name);
            arms.push(arm.as_ref());
        }
        let Some(enum_name) = enum_name else {
            return false;
        };
        self.arms_cover_enum(enum_name, &arms, depth + 1)
    }

    fn arms_cover_enum(&self, enum_name: &str, arms: &[&MatchArmInfo], depth: usize) -> bool {
        let Some(info) = self.enums.get(enum_name) else {
            return false;
        };
        if arms
            .iter()
            .any(|arm| !arm.has_guard && matches!(arm.kind, MatchArmKindInfo::Wildcard))
        {
            return true;
        }
        info.variants.keys().all(|variant| {
            let mut partial = Vec::new();
            for arm in arms {
                if let MatchArmKindInfo::Variant {
                    variant: name,
                    payload,
                    ..
                } = &arm.kind
                    && name == variant
                    && !arm.has_guard
                {
                    if matches!(payload, PayloadCoverage::Full) {
                        return true;
                    }
                    partial.push(payload.clone());
                }
            }
            !partial.is_empty() && self.payloads_cover(&partial, depth)
        })
    }

    pub(super) fn run_exhaustiveness_pass(
        &mut self,
        checkpoint: &mut impl FnMut() -> Result<(), crate::cancel::Cancelled>,
    ) -> Result<(), crate::cancel::Cancelled> {
        let candidates = std::mem::take(&mut self.match_candidates);

        for candidate in candidates {
            checkpoint()?;
            let Some(TypeKind::Named {
                name: scrutinee_enum,
                ..
            }) = candidate.scrutinee_ty
            else {
                continue;
            };

            let Some(enum_info) = self.enums.get(&scrutinee_enum).cloned() else {
                continue;
            };

            self.exhaustiveness_checks += 1;

            let mut wildcard_seen = false;
            let mut covered: BTreeSet<String> = BTreeSet::new();
            let mut partial: std::collections::BTreeMap<String, Vec<PayloadCoverage>> =
                std::collections::BTreeMap::new();

            for arm in &candidate.arms {
                checkpoint()?;
                match &arm.kind {
                    MatchArmKindInfo::Wildcard => {
                        if arm.has_guard {
                            // Guarded wildcard does not count as full coverage —
                            // the guard may fail, so later arms are still reachable.
                        } else if wildcard_seen {
                            self.push_warning(
                                arm.span,
                                "W05",
                                "unreachable wildcard match arm".to_string(),
                            );
                        }
                        if !arm.has_guard {
                            wildcard_seen = true;
                        }
                    }
                    MatchArmKindInfo::Variant {
                        enum_name,
                        variant,
                        payload,
                    } => {
                        let already_covered = wildcard_seen || covered.contains(variant.as_str());
                        if already_covered && !arm.has_guard {
                            self.push_warning(
                                arm.span,
                                "W05",
                                format!("unreachable match arm '{}', already covered", variant),
                            );
                            continue;
                        }

                        let target_enum =
                            enum_name.clone().unwrap_or_else(|| scrutinee_enum.clone());

                        if target_enum != scrutinee_enum {
                            self.push_error(
                                arm.span,
                                "S09",
                                format!(
                                    "match arm enum '{}' does not match '{}'",
                                    target_enum, scrutinee_enum
                                ),
                            );
                            continue;
                        }

                        if !enum_info.variants.contains_key(variant) {
                            self.push_error(
                                arm.span,
                                "S04",
                                format!(
                                    "unknown variant '{}.{}' in match arm",
                                    scrutinee_enum, variant
                                ),
                            );
                            continue;
                        }

                        // A partial payload pattern covers the variant only
                        // together with the other arms (checked below).
                        if !matches!(payload, PayloadCoverage::Full) {
                            if !arm.has_guard {
                                partial.entry(variant.clone()).or_default().push(payload.clone());
                            }
                            continue;
                        }
                        if !arm.has_guard && !covered.insert(variant.clone()) {
                            self.push_warning(
                                arm.span,
                                "W05",
                                format!(
                                    "duplicate/unreachable match arm '{}.{}'",
                                    scrutinee_enum, variant
                                ),
                            );
                        }
                    }
                }
            }

            if !wildcard_seen {
                // In declaration order, the same in every run.
                let mut missing_variants = Vec::new();
                for name in &enum_info.order {
                    checkpoint()?;
                    let nested_cover = partial
                        .get(name)
                        .is_some_and(|payloads| self.payloads_cover(payloads, 0));
                    if !covered.contains(name) && !nested_cover {
                        missing_variants.push(name.clone());
                    }
                }

                if !missing_variants.is_empty() {
                    let mut missing_names = Vec::with_capacity(missing_variants.len());
                    for variant in &missing_variants {
                        checkpoint()?;
                        missing_names.push(format!("{}.{}", scrutinee_enum, variant));
                    }
                    let missing_joined = missing_names.join(", ");

                    self.push_error(
                        candidate.span,
                        "S09",
                        format!(
                            "non-exhaustive match for enum '{}': missing [{}]",
                            scrutinee_enum, missing_joined
                        ),
                    );
                    self.push_suggestion(
                        Some(candidate.span),
                        format!(
                            "add missing arms [{}] or add wildcard '_' arm",
                            missing_joined
                        ),
                    );

                    self.non_exhaustive_matches.push(MatchExhaustivenessIssue {
                        span: candidate.span,
                        enum_name: scrutinee_enum,
                        missing_variants,
                    });
                }
            }
        }
        Ok(())
    }
}
