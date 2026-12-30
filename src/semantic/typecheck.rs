// Quazi Programming Language
// Copyright (c) 2026 quazilang
// SPDX-License-Identifier: 0BSD


use super::*;
use super::value_sites::ValueUse;

impl Analyzer {
    /// Record the resolved internal-ABI value layout of a generic
    /// specialization (or, with empty `type_args`, a concrete function) so
    /// code generation can stop assuming one slot per value, then enforce the
    /// current gate: until the multi-slot internal ABI lands, non-single-slot
    /// parameters and results remain S14 errors. Records are keyed by the
    /// canonical resolved type arguments rather than the lossy mangled name.
    pub(super) fn record_fn_value_layout(
        &mut self,
        function: &str,
        type_args: &[TypeKind],
        params: &[TypeKind],
        return_ty: Option<&TypeKind>,
        variadic: bool,
        span: Span,
    ) {
        if !self.validate_specialization_identity(function, type_args, span) {
            return;
        }
        // A specialization can put a multi-slot value (`[i64; 3]`) into an
        // enum payload that the concrete constructor check never sees
        // (`Channel[[i64; 3]].receive()` returns `Option[[i64; 3]]`).
        if let Some((enum_ty, payload)) = params
            .iter()
            .chain(return_ty)
            .find_map(|ty| self.multi_slot_enum_payload(ty, 0))
        {
            self.push_error(
                span,
                "S14",
                format!(
                    "`{function}` would store `{payload}` in `{enum_ty}`, but enum payloads use the one-slot representation; wrap the value in a Box or a struct"
                ),
            );
            return;
        }
        let key = if type_args.is_empty() {
            function.to_string()
        } else {
            let args = type_args
                .iter()
                .map(|arg| {
                    let resolved = self.resolve_type_aliases(arg);
                    format!("{resolved}")
                })
                .collect::<Vec<_>>()
                .join(",");
            format!("{function}<{args}>")
        };
        let (fixed_params, variadic_element) = if variadic && !params.is_empty() {
            (&params[..params.len() - 1], Some(&params[params.len() - 1]))
        } else {
            (params, None)
        };
        let record = crate::runtime_layout::FnValueLayout {
            params: fixed_params
                .iter()
                .map(|param| {
                    crate::runtime_layout::runtime_layout_info(&self.resolve_type_aliases(param))
                })
                .collect(),
            variadic_element: variadic_element.map(|element| {
                crate::runtime_layout::runtime_layout_info(&self.resolve_type_aliases(element))
            }),
            result: return_ty
                .map(|ty| {
                    crate::runtime_layout::runtime_layout_info(&self.resolve_type_aliases(ty))
                })
                .unwrap_or(crate::runtime_layout::LayoutInfo {
                    layout: crate::runtime_layout::RuntimeValueLayout::Empty,
                    move_kind: crate::runtime_layout::MoveKind::Plain,
                }),
        };
        self.fn_value_layouts.insert(key, record);

        // Multi-slot parameters, results and variadic elements (packed with
        // their slot stride) use the register-block ABI; only values without
        // a fixed slot count cannot be passed.
        if let Some(element) = variadic_element {
            let physical_ty = self.resolve_type_aliases(element);
            if crate::runtime_layout::runtime_value_layout(&physical_ty).slot_count().is_none() {
                self.push_error(
                    span,
                    "S14",
                    format!(
                        "specialization `{function}` cannot pass variadic `{physical_ty}` through the current one-slot internal ABI"
                    ),
                );
            }
        }
    }

    /// Type-check one declaration while polling at statement boundaries.
    ///
    /// A cancellation result intentionally skips scope cleanup: callers must
    /// discard this partially populated analyzer rather than publish it.
    /// Module-level `const` items (В20А): each value must be a constant
    /// expression of the declared number, `bool` or `str` type. They are
    /// evaluated in source order before any function body, so functions
    /// anywhere can use them; a const may use the consts declared before it.
    pub(super) fn evaluate_module_constants(&mut self, program: &crate::parser::ast::Program) {
        for item in &program.items {
            let ItemKind::Const { name, ty, value, .. } = &item.node else {
                continue;
            };
            let declared = self.resolve_type_aliases(&ty.node);
            let allowed = Self::is_integer(&declared)
                || Self::is_float(&declared)
                || matches!(declared, TypeKind::Bool | TypeKind::Str)
                || matches!(&declared, TypeKind::Ref { inner } if matches!(inner.node, TypeKind::Str));
            if !allowed {
                self.push_error(
                    ty.span,
                    "S01",
                    format!("module-level const `{name}` must be a number, `bool` or `str`, not `{declared}`"),
                );
                continue;
            }
            // Calls in the initializer resolve like calls in its module.
            let module = self.module_path_for_span(item.span);
            let previous_module = std::mem::replace(&mut self.current_module_path, module);
            let eval = self.type_check_expr_expected(value, true, Some(&declared));
            self.current_module_path = previous_module;
            // D-035: text computed at compile time (`NAME + "!"`, a function
            // returning `String`) becomes a static `str`; evaluation decides.
            let computed_text = matches!(declared, TypeKind::Str)
                && eval.ty.as_ref().is_some_and(|actual| {
                    matches!(self.resolve_type_aliases(actual), TypeKind::Named { ref name, ref type_args } if name == "String" && type_args.is_empty())
                });
            if let Some(actual) = &eval.ty
                && !computed_text
                && !self.check_expr_compat(value, &declared, actual)
            {
                let message = if super::array_lengths::is_array_length_const(name) {
                    format!("an array length must be a `usize`, got `{actual}`")
                } else {
                    format!("type mismatch: const `{name}` is `{declared}`, got `{actual}`")
                };
                self.push_error(value.span, "S01", message);
            }
            let register_name = if let Some(module) = self.module_path_for_span(item.span) {
                format!("{}.{}", module, name)
            } else {
                name.clone()
            };
            let Some(constant) = eval.const_value else {
                // D-032: calls are evaluated once function bodies are
                // checked; failing then is an error naming the reason.
                if eval.ty.is_some() {
                    self.deferred_module_constants.push(super::const_eval::DeferredConstant {
                        name: name.clone(),
                        register_name,
                        declared,
                        value: value.clone(),
                    });
                }
                continue;
            };
            let constant = self.float_slot_constant(constant, value, &declared);
            self.set_symbol_const_value(&register_name, Some(constant));
        }
    }

    pub(super) fn type_check_item(
        &mut self,
        item: &Item,
        checkpoint: &mut dyn FnMut() -> Result<(), crate::cancel::Cancelled>,
    ) -> Result<(), crate::cancel::Cancelled> {
        checkpoint()?;
        // Skip items disabled by @cfg on this platform.
        let attrs = match &item.node {
            ItemKind::TypeAlias { attributes, .. }
            | ItemKind::Fn { attributes, .. }
            | ItemKind::Struct { attributes, .. }
            | ItemKind::Trait { attributes, .. }
            | ItemKind::Enum { attributes, .. }
            | ItemKind::ForeignGlobal { attributes, .. } => Some(attributes),
            _ => None,
        };
        if let Some(attrs) = attrs
            && !super::item_should_include(attrs)
        {
            return Ok(());
        }
        if let Some(attributes) = attrs {
            for attribute in attributes {
                let field = match attribute.name.as_str() {
                    "no_std" => Some("package.std = false"),
                    "no_crash" => Some("package.crash_handler = false"),
                    "no_mangle" | "no_mangling" => Some("package.mangling = false"),
                    _ => None,
                };
                if let Some(field) = field {
                    self.push_error(
                        attribute.span,
                        "S06",
                        format!(
                            "@{} was removed; configure `{field}` in quazi.toml",
                            attribute.name
                        ),
                    );
                }
                if attribute.name == "test" && !matches!(item.node, ItemKind::Fn { .. }) {
                    self.push_error(
                        attribute.span,
                        "S06",
                        "@test can only annotate a function".to_string(),
                    );
                }
            }
        }
        match &item.node {
            ItemKind::Fn {
                name,
                generic_params,
                params,
                return_ty,
                body,
                attributes,
                unsafe_fn,
                pub_fn,
                c_variadic,
                ..
            } => {
                self.current_generic_params.push(generic_params.clone());
                for param in params {
                    if self.unsupported_function_value(
                        &self.resolve_type_aliases(&self.source_type(&param.ty)),
                    ) {
                        self.push_error(
                            param.ty.span,
                            "S10",
                            format!(
                                "parameter `{}` cannot contain a Quazi function value: a closure environment cannot live in a C function pointer type or a C flexible array member",
                                param.name
                            ),
                        );
                    }
                }
                let returned = self.resolve_type_aliases(&self.source_type(return_ty));
                // A plain `&T` result is allowed when every return derives it
                // from a reference parameter (checked at each `ret`, D-014).
                // An exclusive `&T!` result reborrows an exclusive parameter
                // like a returned holder of one (plan item 53).
                let parameter_reference = matches!(&returned, TypeKind::Ref { inner } | TypeKind::MutRef { inner }
                    if !contains_untracked_reference(&inner.node));
                // An aggregate holding references (`Option[&T]`, `Holder[&T]`,
                // `Array[&T]`) is checked by the borrow checker's escape and
                // result-retention rules, like a struct with a `&T` field.
                let reference_aggregate = matches!(&returned, TypeKind::Named { .. } | TypeKind::Array { .. })
                    && !contains_untracked_reference(&returned);
                // A `fn` value's own borrows are its captures, checked when a
                // closure is returned; references in its signature belong to
                // each call (plan item 48).
                let function_value = matches!(&returned, TypeKind::Fn { .. });
                if contains_non_string_reference(&returned)
                    && !parameter_reference
                    && !reference_aggregate
                    && !function_value
                {
                    self.push_error(
                        return_ty.span,
                        "S10",
                        format!(
                            "function `{name}` may return only a plain shared reference `&T` derived from a reference parameter; return an owned value instead"
                        ),
                    );
                }
                if self.unsupported_function_value(
                    &self.resolve_type_aliases(&self.source_type(return_ty)),
                ) {
                    self.push_error(
                        return_ty.span,
                        "S10",
                        format!(
                            "function `{name}` cannot return an aggregate containing a Quazi function value: a closure environment cannot live in a C function pointer type or a C flexible array member"
                        ),
                    );
                }
                self.validate_foreign_attributes(
                    name,
                    generic_params,
                    params,
                    return_ty,
                    body,
                    attributes,
                    *pub_fn,
                    *c_variadic,
                    item.span,
                );
                let is_foreign = attributes
                    .iter()
                    .any(|a| a.name == "syscall" || a.name == "api" || a.name == "intrinsic");
                if !is_foreign {
                    // Fixed parameters and results may use the multi-slot
                    // register-block ABI. Variadic parameters remain limited to
                    // one slot until vararg packing is generalized.
                    for param in params {
                        if !param.variadic {
                            continue;
                        }
                        let resolved = self.resolve_type_aliases(&self.source_type(&param.ty));
                        // Multi-slot elements are packed with their slot
                        // stride; only representations without a fixed
                        // slot count stay out.
                        if crate::runtime_layout::runtime_value_layout(&resolved)
                                .slot_count()
                                .is_none()
                        {
                            self.push_error(
                                param.ty.span,
                                "S14",
                                format!(
                                    "{} cannot be passed by value in variadic parameter `{}` through the current one-slot internal ABI",
                                    resolved, param.name
                                ),
                            );
                        }
                    }
                }
                // Functions with raw pointer params/return must be declared unsafe fn.
                // @syscall/@api functions are exempt — they are implicitly unsafe via Symbol.unsafe_fn.
                if !unsafe_fn && !is_foreign {
                    let has_raw_ptr = params.iter().any(|p| type_contains_rawptr(&p.ty.node))
                        || type_contains_rawptr(&return_ty.node);
                    if has_raw_ptr {
                        self.push_error(
                            item.span,
                            "S12",
                            format!(
                                "function `{}` with raw pointer types must be declared `unsafe fn`",
                                name
                            ),
                        );
                    }
                }
                if *unsafe_fn {
                    self.unsafe_depth += 1;
                }
                let fn_name = {
                    let base = self
                        .current_fn_name_override
                        .take()
                        .unwrap_or_else(|| name.clone());
                    // Impl methods already have their mangled name ("TypeName.method") via
                    // the override; don't add a module prefix. Runtime __quazi_* symbols and
                    // ordinary top-level fns in namespaced files get the module prefix to
                    // match the declare pass.
                    // `@export` functions keep their bare names, as in the
                    // declare pass and codegen (dependency edges must match).
                    if base.contains('.')
                        || base.starts_with("__quazi_")
                        || attributes.iter().any(|attribute| attribute.name == "export")
                    {
                        base
                    } else if let Some(module) = self.module_path_for_span(item.span) {
                        format!("{}.{}", module, base)
                    } else {
                        base
                    }
                };
                // Record the resolved internal-ABI layout of concrete
                // functions, foreign ones included: Quazi callers reach
                // `@api`/`@syscall`/`@intrinsic` through ordinary wrapper
                // chunks, which adapt to the C or backend convention. Generic
                // templates are recorded per specialization at call sites.
                if generic_params.is_empty() && !*c_variadic {
                    let (fixed_params, variadic_element) = match params.last() {
                        Some(last) if last.variadic => {
                            let fixed = &params[..params.len() - 1];
                            (fixed, Some(&last.ty.node))
                        }
                        _ => (&params[..], None),
                    };
                    let record = crate::runtime_layout::FnValueLayout {
                        params: fixed_params
                            .iter()
                            .map(|param| {
                                crate::runtime_layout::runtime_layout_info(
                                    &self.resolve_type_aliases(&self.source_type(&param.ty)),
                                )
                            })
                            .collect(),
                        variadic_element: variadic_element.map(|element| {
                            crate::runtime_layout::runtime_layout_info(
                                &self
                                    .resolve_type_aliases(&self.source_type_at(element, item.span)),
                            )
                        }),
                        result: crate::runtime_layout::runtime_layout_info(
                            &self.resolve_type_aliases(&self.source_type(return_ty)),
                        ),
                    };
                    self.fn_value_layouts.insert(fn_name.clone(), record);
                }
                let prev_module_path = self.current_module_path.clone();
                self.current_module_path = self.module_path_for_span(item.span);
                self.current_function.push(fn_name);
                self.enter_scope();
                let ignores: Vec<String> = extract_attribute_names(attributes)
                    .into_iter()
                    .filter(|name| name == "ignore" || name.starts_with("ignore("))
                    .collect();
                if !ignores.is_empty() {
                    self.warning_ignore_regions.push((item.span, ignores));
                }
                let fn_is_str_variadic = crate::parser::format::is_format_variadic(params, attributes);
                for p in params {
                    let ty = self.source_type(&p.ty);
                    let ty = if p.variadic {
                        TypeKind::Slice {
                            elem_ty: Box::new(Spanned::new(ty, p.ty.span)),
                        }
                    } else {
                        ty
                    };
                    // Merge function attributes with parameter attributes
                    let mut param_attrs = extract_attribute_names(&p.attributes);
                    // If function has @syscall or @api, add @ignore to suppress unused warnings
                    if is_foreign {
                        param_attrs.push("ignore".to_string());
                    }
                    // str_variadic functions: variadic args are coerced at call sites, not in body
                    if p.variadic && fn_is_str_variadic {
                        param_attrs.push("str_variadic".to_string());
                    }
                    self.declare(
                        p.name.clone(),
                        Symbol {
                            kind: SymbolKind::Parameter,
                            span: p.name_span,
                            ty: Some(ty),
                            params: vec![],
                            used: false,
                            initialized: true,
                            is_import: false,
                            import_path: None,
                            const_value: None,
                            variadic: p.variadic,
                            attributes: param_attrs,
                            public: false,
                            unsafe_fn: false,
                            generic_params: vec![],
                        },
                    );
                }

                let expected = self.source_type(return_ty);

                if name == "main" {
                    if !matches!(
                        expected,
                        TypeKind::Void | TypeKind::Int32 | TypeKind::Uint32 | TypeKind::Never
                    ) {
                        self.push_error(
                            item.span,
                            "S01",
                            format!(
                                "main() return type must be void, i32, u32, or !, got {}",
                                expected
                            ),
                        );
                    }

                    let valid_args = match params.as_slice() {
                        [] => true,
                        [p] => {
                            let ty = self.source_type(&p.ty);
                            matches!(
                                ty,
                                TypeKind::Named {
                                    name,
                                    type_args,
                                    ..
                                } if name == "Array"
                                    && type_args.len() == 1
                                    && matches!(
                                        type_args[0].node,
                                        TypeKind::Str | TypeKind::Ref { .. } | TypeKind::MutRef { .. }
                                    )
                            )
                        }
                        _ => false,
                    };
                    if valid_args && params.len() == 1 {
                        self.main_takes_args = true;
                    } else if !valid_args {
                        self.push_error(
                            item.span,
                            "S01",
                            "main() must take either no parameters or a single `Array[str]` parameter".to_string(),
                        );
                    }
                }

                let guaranteed = if let Some(body) = body {
                    let previous_return = self.current_return_type.replace(expected.clone());
                    let checked = self.type_check_block(body, Some(&expected), checkpoint);
                    self.current_return_type = previous_return;
                    checked?
                } else {
                    true // bodyless declaration — no return check
                };
                if !guaranteed
                    && !is_foreign
                    && !matches!(expected, TypeKind::Void | TypeKind::Never)
                {
                    self.push_error(
                        item.span,
                        "S03",
                        format!(
                            "function `{}` with return type `{}` does not always return a value",
                            name, expected
                        ),
                    );
                }
                self.exit_scope_collect();
                let _ = self.current_generic_params.pop();
                let _ = self.current_function.pop();
                self.current_module_path = prev_module_path;
                if *unsafe_fn {
                    self.unsafe_depth -= 1;
                }
            }
            ItemKind::Struct {
                name,
                generic_params,
                fields,
                is_union,
                attributes,
                ..
            } => {
                self.current_generic_params.push(generic_params.clone());
                self.validate_contiguous_elements_attribute(
                    name,
                    generic_params,
                    fields,
                    *is_union,
                    attributes,
                    item.span,
                );
                for field in fields {
                    let field_name = &field.name;
                    let field_ty = &field.ty;
                    if let Some(message) = reference_field_restriction(&self.resolve_type_aliases(&field_ty.node)) {
                        self.push_error(
                            field_ty.span,
                            "S10",
                            format!("field `{field_name}` in `{name}` {message}"),
                        );
                    }
                    // A closure field owns its environment: structural drops
                    // free it (plan item 39). Closures inside generic
                    // containers (`Option[fn() T]`) are not destroyed yet.
                    let field_resolved = self.resolve_type_aliases(&field_ty.node);
                    if self.unsupported_declared_function_value(&field_resolved) {
                        self.push_error(
                            field_ty.span,
                            "S10",
                            format!(
                                "field `{field_name}` in `{name}` cannot hold a Quazi function value there: a closure environment cannot live in a C function pointer type or a C flexible array member"
                            ),
                        );
                    }
                    // Concrete plain structs store a multi-slot field (a
                    // fixed array, also of owning elements) inline; generic
                    // structs keep one slot per field (their instantiations
                    // are checked at the literal). C aggregates have a real
                    // layout solver.
                    if !self.repr_c_structs.contains(name) && !generic_params.is_empty() {
                        let resolved = self.resolve_type_aliases(&field_ty.node);
                        if !matches!(resolved, TypeKind::Error)
                            && crate::runtime_layout::runtime_value_layout(&resolved)
                                .slot_count()
                                .is_none()
                        {
                            self.push_error(
                                field_ty.span,
                                "S14",
                                format!(
                                    "field `{field_name}` in `{name}` cannot store `{resolved}` through the current one-slot aggregate representation"
                                ),
                            );
                        }
                    }
                }
                if attributes.iter().any(|attr| attr.name == "opaque")
                    && (!fields.is_empty() || !generic_params.is_empty())
                {
                    self.push_error(
                        item.span,
                        "S14",
                        format!("@opaque type `{name}` must be a non-generic empty struct"),
                    );
                }
                if let Some(repr) = attributes.iter().find(|attr| attr.name == "repr") {
                    let valid = matches!(
                        repr.args.first(),
                        Some(AttrArg::Positional(AttrVal::Ident(value))) if value == "C"
                    ) && repr.args.iter().skip(1).all(|arg| match arg {
                        AttrArg::Positional(AttrVal::Ident(value)) => value == "packed",
                        AttrArg::KeyValue(key, AttrVal::Int(value)) => {
                            key == "align"
                                && *value > 0
                                && (*value as usize).is_power_of_two()
                                && *value <= 4096
                        }
                        _ => false,
                    });
                    if !valid {
                        self.push_error(
                            repr.span,
                            "S14",
                            "unsupported representation; use @repr(C), @repr(C, packed), or @repr(C, align=N) with a power-of-two N up to 4096".to_string(),
                        );
                    } else {
                        if !generic_params.is_empty() {
                            self.push_error(
                                item.span,
                                "S14",
                                format!("@repr(C) aggregate `{name}` cannot be generic yet"),
                            );
                        }
                        if fields.is_empty() {
                            self.push_error(
                                item.span,
                                "S14",
                                format!(
                                    "@repr(C) aggregate `{name}` cannot be empty because C has no portable empty-aggregate layout"
                                ),
                            );
                        }
                        for (index, field) in fields.iter().enumerate() {
                            let field_name = &field.name;
                            let field_ty = &field.ty;
                            let bit_width = &field.bit_width;
                            let resolved = self.resolve_type_aliases(&field_ty.node);
                            let field_supported = ffi_aggregate_field(&resolved);
                            if !field_supported {
                                self.push_error(
                                    field_ty.span,
                                    "S14",
                                    format!(
                                        "@repr(C) field `{field_name}` in `{name}` must be a C scalar or final flexible array member"
                                    ),
                                );
                            }
                            if let Some(width) = bit_width {
                                let Some(storage_bits) = ffi_integer_bits(&resolved) else {
                                    self.push_error(
                                        field_ty.span,
                                        "S14",
                                        format!("bitfield `{field_name}` in `{name}` must use an integer type"),
                                    );
                                    continue;
                                };
                                if usize::from(*width) > storage_bits {
                                    self.push_error(
                                        field_ty.span,
                                        "S14",
                                        format!(
                                            "bitfield `{field_name}` width {} exceeds its {}-bit storage type",
                                            width, storage_bits
                                        ),
                                    );
                                }
                            }
                            if matches!(resolved, TypeKind::FlexibleArray { .. }) {
                                if *is_union {
                                    self.push_error(
                                        field_ty.span,
                                        "S14",
                                        "a union cannot contain a flexible array member"
                                            .to_string(),
                                    );
                                }
                                if index + 1 != fields.len() {
                                    self.push_error(
                                        field_ty.span,
                                        "S14",
                                        format!("flexible array member `{field_name}` must be the final field"),
                                    );
                                }
                                if bit_width.is_some() {
                                    self.push_error(
                                        field_ty.span,
                                        "S14",
                                        "a flexible array member cannot be a bitfield".to_string(),
                                    );
                                }
                            }
                        }
                    }
                } else if *is_union {
                    self.push_error(
                        item.span,
                        "S14",
                        format!("union `{name}` requires @repr(C)"),
                    );
                }
                self.current_generic_params.pop();
            }
            // Evaluated before every function by `evaluate_module_constants`.
            ItemKind::Const { .. } => {}
            ItemKind::ForeignGlobal {
                name,
                ty,
                attributes,
                ..
            } => {
                let api_attributes: Vec<&Attribute> = attributes
                    .iter()
                    .filter(|attribute| attribute.name == "api")
                    .collect();
                if api_attributes.len() != 1 {
                    self.push_error(
                        item.span,
                        "S14",
                        format!("foreign global `{name}` requires exactly one @api attribute"),
                    );
                } else {
                    let api = api_attributes[0];
                    let valid_args = matches!(
                        api.args.as_slice(),
                        [] | [AttrArg::Positional(AttrVal::Str(_))]
                    );
                    if !valid_args {
                        self.push_error(
                            api.span,
                            "S14",
                            "@api on a foreign global accepts no argument or one string symbol"
                                .to_string(),
                        );
                    }
                }
                if attributes.iter().any(|attribute| {
                    matches!(attribute.name.as_str(), "export" | "syscall" | "intrinsic")
                }) {
                    self.push_error(
                        item.span,
                        "S14",
                        format!("foreign global `{name}` only supports @api and @cfg attributes"),
                    );
                }
                let resolved = self.resolve_type_aliases(&ty.node);
                if !ffi_primitive(&resolved) || matches!(resolved, TypeKind::Void) {
                    self.push_error(
                        ty.span,
                        "S14",
                        format!(
                            "foreign global `{name}` must use a C scalar, pointer, or C function-pointer type"
                        ),
                    );
                }
            }
            ItemKind::Enum {
                name,
                generic_params,
                variants,
                ..
            } => {
                self.current_generic_params.push(generic_params.clone());
                for variant in variants {
                    for payload in &variant.payload_types {
                        if let Some(message) = reference_field_restriction(&self.resolve_type_aliases(&payload.node)) {
                            self.push_error(
                                payload.span,
                                "S10",
                                format!("payload `{name}.{}` {message}", variant.name),
                            );
                        }
                        let payload_resolved = self.resolve_type_aliases(&payload.node);
                        if self.unsupported_declared_function_value(&payload_resolved) {
                            self.push_error(
                                payload.span,
                                "S10",
                                format!(
                                    "payload `{name}.{}` cannot hold a Quazi function value there: a closure environment cannot live in a C function pointer type or a C flexible array member",
                                    variant.name
                                ),
                            );
                        }
                        // Enum storage reserves one slot per payload value.
                        let resolved = self.resolve_type_aliases(&payload.node);
                        if !matches!(resolved, TypeKind::Error)
                            && crate::runtime_layout::runtime_value_layout(&resolved)
                                .slot_count().is_none()
                        {
                            self.push_error(
                                payload.span,
                                "S14",
                                format!(
                                    "payload `{name}.{}` cannot store `{resolved}` through the current one-slot enum representation",
                                    variant.name
                                ),
                            );
                        }
                    }
                }
                self.current_generic_params.pop();
            }
            ItemKind::Import(_) => {}
            ItemKind::Trait {
                name,
                generic_params,
                methods,
                ..
            } => {
                self.current_generic_params.push(generic_params.clone());
                for method in methods {
                    self.current_generic_params
                        .push(method.generic_params.clone());
                    for param in &method.params {
                        if self.unsupported_function_value(
                            &self.resolve_type_aliases(&param.node),
                        ) {
                            self.push_error(
                                param.span,
                                "S10",
                                format!(
                                    "trait method `{name}.{}` cannot store an owned function value inside a parameter aggregate: a closure environment cannot live in a C function pointer type or a C flexible array member",
                                    method.name
                                ),
                            );
                        }
                    }
                    // A method with an explicit receiver may return a plain `&T`
                    // derived from it (each implementation's `ret` is checked).
                    let returned = self.resolve_type_aliases(&method.return_ty.node);
                    let receiver_reference = method.param_names.first().is_some_and(|name| name == "self")
                        && matches!(&returned, TypeKind::Ref { inner } if !contains_non_string_reference(&inner.node));
                    if contains_non_string_reference(&returned) && !receiver_reference {
                        self.push_error(
                            method.return_ty.span,
                            "S10",
                            format!(
                                "trait method `{name}.{}` may return only a plain `&T` derived from its `self` receiver",
                                method.name
                            ),
                        );
                    }
                    if self.unsupported_function_value(
                        &self.resolve_type_aliases(&method.return_ty.node),
                    ) {
                        self.push_error(
                            method.return_ty.span,
                            "S10",
                            format!(
                                "trait method `{name}.{}` cannot return an aggregate containing an owned function value: a closure environment cannot live in a C function pointer type or a C flexible array member",
                                method.name
                            ),
                        );
                    }
                    self.current_generic_params.pop();
                }
                self.current_generic_params.pop();
            }
            ItemKind::Impl {
                for_ty,
                trait_ty,
                methods,
                ..
            } => {
                let type_name = crate::semantic::declare::type_kind_base_name(&for_ty.node);
                let impl_generic_params = self.resolved_impl_generic_parameters(&for_ty.node);
                self.current_generic_params.push(impl_generic_params);
                if let Some(trait_ty) = trait_ty {
                    // Impls are found by the target's name, so one for a
                    // reference (`impl Index[usize, i64] for &G!`) was taken
                    // for `G` values (plan C20es).
                    if matches!(self.resolve_type_aliases(&for_ty.node), TypeKind::Ref { .. } | TypeKind::MutRef { .. }) {
                        self.push_error(
                            item.span,
                            "S14",
                            format!(
                                "a trait cannot be implemented for the reference `{}`; implement it for the referenced type",
                                for_ty.node
                            ),
                        );
                    }
                    self.validate_trait_impl_conformance(trait_ty, for_ty, methods, item.span);
                }
                for method in methods {
                    if let ItemKind::Fn {
                        name,
                        params,
                        return_ty,
                        attributes,
                        unsafe_fn,
                        c_variadic,
                        ..
                    } = &method.node
                    {
                        self.validate_impl_receiver(for_ty, name, params);
                        if name == "free"
                            && matches!(
                                self.resolve_type_aliases(&for_ty.node),
                                TypeKind::Named { .. }
                            )
                            && params.first().is_some_and(|param| {
                                param.name == "self"
                                    && !matches!(
                                        param.ty.node,
                                        TypeKind::Ref { .. } | TypeKind::MutRef { .. }
                                    )
                            })
                            && !matches!(self.resolve_type_aliases(&return_ty.node), TypeKind::Void)
                        {
                            self.push_error(
                                method.span,
                                "S14",
                                "a consuming `free(self)` destructor must return void; use another method name for ownership transfer or fallible cleanup".to_string(),
                            );
                        }
                        // A destructor runs for every value of its type, found
                        // by the type's name: one declared for some type
                        // arguments (`impl W[String]`) ran for a `W[i64]` too
                        // (plan C20gd).
                        if name == "free"
                            && params.first().is_some_and(|param| {
                                param.name == "self"
                                    && !matches!(
                                        param.ty.node,
                                        TypeKind::Ref { .. } | TypeKind::MutRef { .. }
                                    )
                            })
                            && let TypeKind::Named { name: target, type_args } = self.resolve_type_aliases(&for_ty.node)
                            && !type_args.is_empty()
                        {
                            let binders = self.current_generic_params.last().cloned().unwrap_or_default();
                            let mut seen = HashSet::new();
                            // Through an alias (`impl WS` of `type WS =
                            // W[String]`) the target has no binders.
                            let aliased = !matches!(&for_ty.node, TypeKind::Named { type_args, .. } if !type_args.is_empty());
                            let covers_every_instance = !aliased && type_args.iter().all(|argument| {
                                matches!(&argument.node, TypeKind::Named { name, type_args }
                                    if type_args.is_empty() && binders.contains(name) && seen.insert(name.clone()))
                            });
                            if !covers_every_instance {
                                let declared = self
                                    .declared_type_parameters(&target)
                                    .filter(|params| params.len() == type_args.len())
                                    .map_or_else(|| vec!["T".to_string(); type_args.len()], Clone::clone)
                                    .join(", ");
                                self.push_error(
                                    method.span,
                                    "S14",
                                    format!(
                                        "a consuming `free(self)` destructor runs for every `{target}` value, so it must be declared for all of them (`impl {target}[{declared}]`), not for `{}`",
                                        self.resolve_type_aliases(&for_ty.node)
                                    ),
                                );
                            }
                        }
                        let replacement_attrs = attributes
                            .iter()
                            .filter(|attribute| attribute.name == "contiguous_element_replace")
                            .collect::<Vec<_>>();
                        if !replacement_attrs.is_empty() {
                            let element = match (
                                &for_ty.node,
                                self.contiguous_element_contracts.get(&type_name),
                            ) {
                                (TypeKind::Named { type_args, .. }, Some(contract)) => {
                                    type_args.get(contract.element_param_index)
                                }
                                _ => None,
                            };
                            let valid = replacement_attrs.len() == 1
                                && replacement_attrs[0].args.is_empty()
                                && !unsafe_fn
                                && !c_variadic
                                && matches!(return_ty.node, TypeKind::Void)
                                && params.len() == 3
                                && matches!(params.first().map(|param| &param.ty.node), Some(TypeKind::MutRef { inner }) if self.resolve_type_aliases(&inner.node).to_string() == self.resolve_type_aliases(&for_ty.node).to_string())
                                && matches!(
                                    params.get(1).map(|param| &param.ty.node),
                                    Some(TypeKind::Usize)
                                )
                                && element.is_some_and(|element| {
                                    self.resolve_type_aliases(&params[2].ty.node).to_string()
                                        == self.resolve_type_aliases(&element.node).to_string()
                                });
                            if !valid {
                                self.push_error(
                                    method.span,
                                    "S14",
                                    "@contiguous_element_replace requires one safe, non-variadic method with `self: &Container[...]!`, usize index, declared element value, and void result".to_string(),
                                );
                            }
                        }
                        let removal_attrs = attributes
                            .iter()
                            .filter(|attribute| attribute.name == "contiguous_element_remove")
                            .collect::<Vec<_>>();
                        if !removal_attrs.is_empty() {
                            let element = match (
                                &for_ty.node,
                                self.contiguous_element_contracts.get(&type_name),
                            ) {
                                (TypeKind::Named { type_args, .. }, Some(contract)) => {
                                    type_args.get(contract.element_param_index)
                                }
                                _ => None,
                            };
                            let valid = removal_attrs.len() == 1
                                && removal_attrs[0].args.is_empty()
                                && !unsafe_fn
                                && !c_variadic
                                && params.len() == 2
                                && matches!(params.first().map(|param| &param.ty.node), Some(TypeKind::MutRef { inner }) if self.resolve_type_aliases(&inner.node).to_string() == self.resolve_type_aliases(&for_ty.node).to_string())
                                && matches!(
                                    params.get(1).map(|param| &param.ty.node),
                                    Some(TypeKind::Usize)
                                )
                                && element.is_some_and(|element| {
                                    self.resolve_type_aliases(&return_ty.node).to_string()
                                        == self.resolve_type_aliases(&element.node).to_string()
                                });
                            if !valid {
                                self.push_error(
                                    method.span,
                                    "S14",
                                    "@contiguous_element_remove requires one safe, non-variadic method with `self: &Container[...]!`, usize index, and the declared element result".to_string(),
                                );
                            }
                        }
                        let borrow_attrs = attributes
                            .iter()
                            .filter(|attribute| attribute.name == "contiguous_element_borrow")
                            .collect::<Vec<_>>();
                        if !borrow_attrs.is_empty() {
                            let element = match (
                                &for_ty.node,
                                self.contiguous_element_contracts.get(&type_name),
                            ) {
                                (TypeKind::Named { type_args, .. }, Some(contract)) => {
                                    type_args.get(contract.element_param_index)
                                }
                                _ => None,
                            };
                            let valid = borrow_attrs.len() == 1
                                && borrow_attrs[0].args.is_empty()
                                && !unsafe_fn
                                && !c_variadic
                                && params.len() == 2
                                && matches!(params.first().map(|param| &param.ty.node), Some(TypeKind::Ref { inner }) if self.resolve_type_aliases(&inner.node).to_string() == self.resolve_type_aliases(&for_ty.node).to_string())
                                && matches!(
                                    params.get(1).map(|param| &param.ty.node),
                                    Some(TypeKind::Usize)
                                )
                                && element.is_some_and(|element| {
                                    matches!(&return_ty.node, TypeKind::Ref { inner }
                                        if self.resolve_type_aliases(&inner.node).to_string()
                                            == self.resolve_type_aliases(&element.node).to_string())
                                });
                            if !valid {
                                self.push_error(
                                    method.span,
                                    "S14",
                                    "@contiguous_element_borrow requires one safe, non-variadic method with `self: &Container[...]`, usize index, and a `&Element` result".to_string(),
                                );
                            }
                        }
                        self.current_fn_name_override = Some(format!("{}.{}", type_name, name));
                    }
                    self.type_check_item(method, checkpoint)?;
                }
                let _ = self.current_generic_params.pop();
            }
            // Type aliases are just name bindings — no code to type-check.
            ItemKind::TypeAlias {
                name,
                generic_params,
                aliased_type,
                attributes,
                ..
            } => {
                self.current_generic_params.push(generic_params.clone());
                if self.unsupported_function_value(
                    &self.resolve_type_aliases(&aliased_type.node),
                ) {
                    self.push_error(
                        aliased_type.span,
                        "S10",
                        format!(
                            "type alias `{name}` cannot contain an owned function value: a closure environment cannot live in a C function pointer type or a C flexible array member"
                        ),
                    );
                }
                if let Some(repr) = attributes.iter().find(|attribute| attribute.name == "repr") {
                    let is_c = matches!(
                        repr.args.as_slice(),
                        [AttrArg::Positional(AttrVal::Ident(value))] if value == "C"
                    );
                    if !is_c || !matches!(aliased_type.node, TypeKind::Fn { .. }) {
                        self.push_error(
                            repr.span,
                            "S14",
                            "@repr(C) on a type alias requires `type Name = fn(...) Return`"
                                .to_string(),
                        );
                    }
                    if !generic_params.is_empty() {
                        self.push_error(
                            item.span,
                            "S14",
                            format!("C function pointer alias `{name}` cannot be generic"),
                        );
                    }
                    if let TypeKind::Fn { params, return_ty } = &aliased_type.node {
                        for param in params {
                            let resolved = self.resolve_type_aliases(&param.node);
                            let supported = ffi_primitive(&resolved)
                                || matches!(
                                    &resolved,
                                    TypeKind::Named { name, type_args }
                                        if type_args.is_empty()
                                            && self.repr_c_structs.contains(name)
                                            && !self.flexible_array_structs.contains(name)
                                );
                            if !supported || matches!(resolved, TypeKind::Void) {
                                self.push_error(
                                    param.span,
                                    "S14",
                                    format!(
                                        "C function pointer `{name}` has unsupported parameter type `{}`",
                                        param.node
                                    ),
                                );
                            }
                        }
                        let resolved = self.resolve_type_aliases(&return_ty.node);
                        let supported = ffi_primitive(&resolved)
                            || matches!(
                                &resolved,
                                TypeKind::Named { name, type_args }
                                    if type_args.is_empty()
                                        && self.repr_c_structs.contains(name)
                                        && !self.flexible_array_structs.contains(name)
                            );
                        if !supported {
                            self.push_error(
                                return_ty.span,
                                "S14",
                                format!(
                                    "C function pointer `{name}` has unsupported return type `{}`",
                                    return_ty.node
                                ),
                            );
                        }
                    }
                }
                self.current_generic_params.pop();
            }
        }
        Ok(())
    }

    fn validate_contiguous_elements_attribute(
        &mut self,
        name: &str,
        generic_params: &[String],
        fields: &[AggregateField],
        is_union: bool,
        attributes: &[Attribute],
        item_span: Span,
    ) {
        let attrs = attributes
            .iter()
            .filter(|attribute| attribute.name == "contiguous_elements")
            .collect::<Vec<_>>();
        if attrs.is_empty() {
            return;
        }
        if attrs.len() != 1 {
            self.push_error(
                attrs[1].span,
                "S14",
                format!("@contiguous_elements may appear at most once on `{name}`"),
            );
            return;
        }
        let attr = attrs[0];
        if is_union || self.repr_c_structs.contains(name) {
            self.push_error(
                attr.span,
                "S14",
                format!("@contiguous_elements requires an ordinary non-C struct, not `{name}`"),
            );
            return;
        }

        let mut element = None;
        let mut pointer = None;
        let mut length = None;
        for argument in &attr.args {
            let AttrArg::KeyValue(key, AttrVal::Ident(value)) = argument else {
                self.push_error(
                    attr.span,
                    "S14",
                    format!("@contiguous_elements on `{name}` requires named identifier arguments"),
                );
                return;
            };
            let slot = match key.as_str() {
                "element" => &mut element,
                "pointer" => &mut pointer,
                "length" => &mut length,
                _ => {
                    self.push_error(
                        attr.span,
                        "S14",
                        format!("@contiguous_elements on `{name}` has unknown argument `{key}`"),
                    );
                    return;
                }
            };
            if slot.replace(value.as_str()).is_some() {
                self.push_error(
                    attr.span,
                    "S14",
                    format!("@contiguous_elements on `{name}` repeats `{key}`"),
                );
                return;
            }
        }
        let Some(element) = element else {
            self.push_error(
                attr.span,
                "S14",
                format!("@contiguous_elements on `{name}` requires `element=...`"),
            );
            return;
        };
        let Some(pointer) = pointer else {
            self.push_error(
                attr.span,
                "S14",
                format!("@contiguous_elements on `{name}` requires `pointer=...`"),
            );
            return;
        };
        let Some(length) = length else {
            self.push_error(
                attr.span,
                "S14",
                format!("@contiguous_elements on `{name}` requires `length=...`"),
            );
            return;
        };
        let element_param_index = generic_params
            .iter()
            .position(|parameter| parameter == element);
        if element_param_index.is_none() {
            self.push_error(
                attr.span,
                "S14",
                format!(
                    "@contiguous_elements on `{name}` names `{element}`, which is not a generic parameter"
                ),
            );
        }
        let pointer_valid = matches!(
            fields.iter().find(|field| field.name == pointer),
            Some(field) if matches!(field.ty.node, TypeKind::RawPtr { .. })
        );
        match fields.iter().find(|field| field.name == pointer) {
            Some(field) if matches!(field.ty.node, TypeKind::RawPtr { .. }) => {}
            Some(_) => self.push_error(
                attr.span,
                "S14",
                format!(
                    "@contiguous_elements pointer field `{name}.{pointer}` must have a raw-pointer type"
                ),
            ),
            None => self.push_error(
                attr.span,
                "S14",
                format!(
                    "@contiguous_elements on `{name}` names missing pointer field `{pointer}`"
                ),
            ),
        }
        let length_valid = matches!(
            fields.iter().find(|field| field.name == length),
            Some(field) if matches!(field.ty.node, TypeKind::Usize)
        );
        match fields.iter().find(|field| field.name == length) {
            Some(field) if matches!(field.ty.node, TypeKind::Usize) => {}
            Some(_) => self.push_error(
                attr.span,
                "S14",
                format!("@contiguous_elements length field `{name}.{length}` must have type usize"),
            ),
            None => self.push_error(
                attr.span,
                "S14",
                format!("@contiguous_elements on `{name}` names missing length field `{length}`"),
            ),
        }
        let destructor = format!("{name}.free");
        let destructor_valid = self.consuming_receiver_methods.contains(&destructor);
        if !destructor_valid {
            self.push_error(
                item_span,
                "S14",
                format!(
                    "@contiguous_elements on `{name}` requires consuming `fn free(self: {name}[...])`"
                ),
            );
        }
        if let Some(element_param_index) = element_param_index
            && pointer_valid
            && length_valid
            && destructor_valid
        {
            self.contiguous_element_contracts.insert(
                name.to_string(),
                ContiguousElementContract {
                    element_param_index,
                    pointer_field: pointer.to_string(),
                    length_field: length.to_string(),
                },
            );
        }
    }

    fn validate_trait_impl_conformance(
        &mut self,
        trait_ty: &Type,
        for_ty: &Type,
        methods: &[Item],
        impl_span: Span,
    ) {
        let canonical_trait = Spanned::new(self.source_type(trait_ty), trait_ty.span);
        let trait_ty = &canonical_trait;
        let canonical_target = Spanned::new(self.source_type(for_ty), for_ty.span);
        let for_ty = &canonical_target;
        let trait_name = crate::semantic::declare::type_kind_base_name(&trait_ty.node);
        let Some(signatures) = self.trait_method_signatures.get(&trait_name).cloned() else {
            self.push_error(
                trait_ty.span,
                "S04",
                format!("unknown trait `{trait_name}` in implementation"),
            );
            return;
        };

        let trait_generic_params = self
            .resolve_symbol(&trait_name)
            .map(|symbol| symbol.generic_params)
            .unwrap_or_default();
        let trait_type_args: &[Type] = match &trait_ty.node {
            TypeKind::Named { type_args, .. } => type_args.as_slice(),
            _ => &[],
        };
        if trait_generic_params.len() != trait_type_args.len() {
            self.push_error(
                trait_ty.span,
                "S14",
                format!(
                    "trait `{trait_name}` expects {} type argument(s), got {}",
                    trait_generic_params.len(),
                    trait_type_args.len()
                ),
            );
            return;
        }
        let substitution: std::collections::HashMap<String, TypeKind> = trait_generic_params
            .iter()
            .zip(trait_type_args)
            .map(|(name, ty)| (name.clone(), ty.node.clone()))
            .collect();

        for (method_name, signature) in signatures {
            let implementation = methods.iter().find(|method| {
                matches!(
                    &method.node,
                    ItemKind::Fn { name, attributes, .. }
                        if name == &method_name && super::item_should_include(attributes)
                )
            });
            let Some(implementation) = implementation else {
                self.push_error(
                    impl_span,
                    "S14",
                    format!("implementation of `{trait_name}` is missing method `{method_name}`"),
                );
                continue;
            };
            let ItemKind::Fn {
                params,
                return_ty,
                generic_params,
                unsafe_fn,
                ..
            } = &implementation.node
            else {
                unreachable!();
            };
            self.current_generic_params.push(generic_params.clone());

            if *unsafe_fn {
                self.push_error(
                    implementation.span,
                    "S14",
                    format!(
                        "method `{trait_name}.{method_name}` is safe in the trait declaration and cannot be implemented as unsafe"
                    ),
                );
            }

            if *generic_params != signature.generic_params {
                self.push_error(
                    implementation.span,
                    "S14",
                    format!(
                        "method `{trait_name}.{method_name}` generic parameters do not match the trait declaration"
                    ),
                );
            }

            let mut expected_params = Vec::new();
            if !signature.has_explicit_receiver && !signature.associated {
                expected_params.push(for_ty.node.clone());
            }
            if signature.associated {
                // Its result must not borrow from its arguments (checked after
                // result retention), so bounded `T.method(...)` calls are fresh.
                self.associated_impl_methods.push((
                    super::declare::type_kind_base_name(&for_ty.node),
                    method_name.clone(),
                    implementation.span,
                    substitute_self_type(&return_ty.node, &for_ty.node),
                ));
            }
            expected_params.extend(signature.params.iter().map(|param| {
                let substituted = substitute_type_kind(param, &substitution);
                substitute_self_type(&substituted, &for_ty.node)
            }));
            let runtime_param_count = params.len();
            let method_binders = self
                .current_generic_params
                .iter()
                .flatten()
                .chain(generic_params)
                .cloned()
                .collect::<Vec<_>>();
            let actual_params: Vec<TypeKind> = params[..runtime_param_count]
                .iter()
                .map(|param| {
                    self.canonical_source_type(&param.ty.node, &method_binders, param.ty.span)
                })
                .collect();
            // A trait method cannot be variadic, so calls through the trait
            // (`g[i]`, a bound, `dyn`) pass one plain value where a variadic
            // implementation reads a slice (plan C20fr).
            if let Some(variadic) = params.iter().find(|param| param.variadic) {
                self.push_error(
                    variadic.ty.span,
                    "S14",
                    format!(
                        "method `{trait_name}.{method_name}` cannot take the variadic parameter `{}`: trait methods are not variadic",
                        variadic.name
                    ),
                );
            }
            if expected_params.len() != actual_params.len() {
                self.push_error(
                    implementation.span,
                    "S14",
                    format!(
                        "method `{trait_name}.{method_name}` expects {} parameter(s) including its receiver, implementation declares {}",
                        expected_params.len(),
                        actual_params.len()
                    ),
                );
            } else {
                for (index, (expected, actual)) in
                    expected_params.iter().zip(&actual_params).enumerate()
                {
                    // Calls through the trait (`g[0]`, `Display`, bounds,
                    // `dyn`) lend what the trait declares: an implementation
                    // cannot demand `&T!` where the trait passes `&T`.
                    let mismatch = self
                        .types_have_same_runtime_shape(expected, actual)
                        .then(|| self.reference_mutability_mismatch(expected, actual))
                        .flatten();
                    let what = if params[index].name == "self" {
                        "receiver `self`".to_string()
                    } else {
                        format!("parameter {}", index + 1)
                    };
                    if let Some((declared, implemented)) = mismatch {
                        let detail = if declared.to_string() == expected.to_string() {
                            String::new()
                        } else {
                            format!(" (the trait has `{declared}` where the implementation has `{implemented}`)")
                        };
                        self.push_error(
                            params[index].ty.span,
                            "S14",
                            format!(
                                "method `{trait_name}.{method_name}` {what} must be `{expected}`, got `{actual}`{detail}: calls through the trait lend references as the trait declares them, so `&T` and `&T!` must match it exactly"
                            ),
                        );
                    } else if !self.types_have_same_runtime_shape(expected, actual) {
                        self.push_error(
                            params[index].ty.span,
                            "S14",
                            format!("method `{trait_name}.{method_name}` {what} must be `{expected}`, got `{actual}`"),
                        );
                    }
                }
            }

            let expected_return = substitute_self_type(
                &substitute_type_kind(&signature.return_ty, &substitution),
                &for_ty.node,
            );
            let actual_return =
                self.canonical_source_type(&return_ty.node, &method_binders, return_ty.span);
            if !self.types_have_same_runtime_shape(&expected_return, &actual_return) {
                self.push_error(
                    return_ty.span,
                    "S14",
                    format!(
                        "method `{trait_name}.{method_name}` must return `{expected_return}`, got `{}`",
                        return_ty.node
                    ),
                );
            } else if let Some((declared, implemented)) = match (
                self.resolve_type_aliases(&expected_return),
                self.resolve_type_aliases(&actual_return),
            ) {
                // A returned `&T!` is usable as the trait's `&T`; what it
                // points to must still match. Not where the layouts differ:
                // `&str` (also `&&str`) is the view itself, `&str!` the
                // address of a `str` variable (D-030).
                (TypeKind::Ref { inner: expected }, TypeKind::MutRef { inner: actual })
                    if self.exclusive_lends_as_shared(&expected_return, &actual_return) =>
                {
                    self.reference_mutability_mismatch(&expected.node, &actual.node)
                }
                _ => self.reference_mutability_mismatch(&expected_return, &actual_return),
            } {
                self.push_error(
                    return_ty.span,
                    "S14",
                    format!(
                        "method `{trait_name}.{method_name}` must return `{expected_return}`, got `{}` (the trait has `{declared}` where the implementation has `{implemented}`): references inside the result must match the trait exactly",
                        return_ty.node
                    ),
                );
            }
            self.current_generic_params.pop();
        }
    }

    /// The first reference whose mutability differs between the trait's
    /// `expected` and the implementation's `actual` type (`(&W, &W!)`), at
    /// any depth. Calls through the trait (`g[i]`, `Display`, bounds, `dyn`)
    /// lend what the trait declares, and a value behind a reference, a
    /// type argument (`Channel[T]` is written through `&`) or a function
    /// type can flow both ways, so references must match exactly; `&str!`
    /// also has another layout than `&str` (D-030).
    fn reference_mutability_mismatch(&self, expected: &TypeKind, actual: &TypeKind) -> Option<(TypeKind, TypeKind)> {
        let expected = self.resolve_type_aliases(expected);
        let actual = self.resolve_type_aliases(actual);
        match (&expected, &actual) {
            (TypeKind::Ref { .. }, TypeKind::MutRef { .. }) | (TypeKind::MutRef { .. }, TypeKind::Ref { .. }) => {
                Some((expected.clone(), actual.clone()))
            }
            (TypeKind::Ref { inner: expected }, TypeKind::Ref { inner: actual })
            | (TypeKind::MutRef { inner: expected }, TypeKind::MutRef { inner: actual })
            | (TypeKind::Array { elem_ty: expected, .. }, TypeKind::Array { elem_ty: actual, .. })
            | (TypeKind::Slice { elem_ty: expected }, TypeKind::Slice { elem_ty: actual })
            | (TypeKind::FlexibleArray { elem_ty: expected }, TypeKind::FlexibleArray { elem_ty: actual }) => {
                self.reference_mutability_mismatch(&expected.node, &actual.node)
            }
            (
                TypeKind::Named { type_args: expected_args, .. },
                TypeKind::Named { type_args: actual_args, .. },
            ) => expected_args
                .iter()
                .zip(actual_args)
                .find_map(|(expected, actual)| self.reference_mutability_mismatch(&expected.node, &actual.node)),
            (
                TypeKind::Fn { params: expected_params, return_ty: expected_return }
                | TypeKind::CFn { params: expected_params, return_ty: expected_return },
                TypeKind::Fn { params: actual_params, return_ty: actual_return }
                | TypeKind::CFn { params: actual_params, return_ty: actual_return },
            ) => expected_params
                .iter()
                .zip(actual_params)
                .chain(std::iter::once((expected_return.as_ref(), actual_return.as_ref())))
                .find_map(|(expected, actual)| self.reference_mutability_mismatch(&expected.node, &actual.node)),
            _ => None,
        }
    }

    fn validate_impl_receiver(&mut self, for_ty: &Type, method_name: &str, params: &[Param]) {
        let Some(receiver) = params.first().filter(|param| param.name == "self") else {
            return;
        };
        let receiver_ty = match &receiver.ty.node {
            TypeKind::Ref { inner } | TypeKind::MutRef { inner } => &inner.node,
            ty => ty,
        };
        if !self.types_compatible(&for_ty.node, receiver_ty) {
            self.push_error(
                receiver.ty.span,
                "S14",
                format!(
                    "receiver `self` of method `{method_name}` must be `{}`, `&{}`, or `&{}!`, got {}",
                    for_ty.node, for_ty.node, for_ty.node, receiver.ty.node
                ),
            );
        }
    }

    /// Returns the explicit receiver capabilities of an inherent method for a
    /// concrete receiver type. Imports can retain a qualified display name
    /// while impl symbols use the declaring leaf name, so both canonical keys
    /// are considered here rather than in each method-call check.
    pub(super) fn explicit_method_receiver_capabilities(
        &self,
        receiver_ty: &TypeKind,
        method: &str,
    ) -> (bool, bool) {
        if let Some(capabilities) = self.bounded_receiver_capabilities(receiver_ty, method) {
            return capabilities;
        }
        let resolved = self.resolve_type_aliases(receiver_ty);
        let type_name = super::declare::type_kind_base_name(&resolved);
        let declared_type_name = type_name.rsplit('.').next().unwrap_or(type_name.as_str());
        let method_names = [
            format!("{}.{}", type_name, method),
            format!("{}.{}", declared_type_name, method),
        ];
        (
            method_names
                .iter()
                .any(|name| self.explicit_shared_receiver_methods.contains(name)),
            method_names
                .iter()
                .any(|name| self.explicit_exclusive_receiver_methods.contains(name)),
        )
    }

    /// A method reached through a generic bound has the receiver its trait
    /// declares: `self: &Self` is shared, `self: &mut Self` exclusive, and an
    /// implicit receiver is the value itself.
    fn bounded_receiver_capabilities(
        &self,
        receiver_ty: &TypeKind,
        method: &str,
    ) -> Option<(bool, bool)> {
        let receiver = self.behind_references(receiver_ty);
        // A `dyn Trait` receiver has the receiver its trait method declares.
        if let TypeKind::Dyn { trait_name } = &receiver {
            // Its vtable is reached through one reference.
            if self.is_nested_trait_object(receiver_ty) {
                return Some((false, false));
            }
            let signature = self
                .trait_method_signatures
                .get(trait_name.as_str())
                .and_then(|methods| methods.get(method))?
                .clone();
            if !signature.has_explicit_receiver {
                return Some((false, false));
            }
            return Some(match signature.params.first().map(|ty| self.resolve_type_aliases(ty)) {
                Some(TypeKind::Ref { .. }) => (true, false),
                Some(TypeKind::MutRef { .. }) => (false, true),
                _ => (false, false),
            });
        }
        let TypeKind::Named { name: param, type_args } = &receiver else {
            return None;
        };
        if !type_args.is_empty()
            || !self.current_generic_params.iter().any(|scope| scope.contains(param))
        {
            return None;
        }
        let signature = self
            .current_generic_bounds()
            .into_iter()
            .filter(|(bounded, _)| bounded == param)
            .find_map(|(_, bound)| {
                self.bound_trait_signatures(&bound)
                    .and_then(|methods| methods.get(method).cloned())
            })?;
        if !signature.has_explicit_receiver {
            return Some((false, false));
        }
        Some(match signature.params.first().map(|ty| self.resolve_type_aliases(ty)) {
            Some(TypeKind::Ref { .. }) => (true, false),
            Some(TypeKind::MutRef { .. }) => (false, true),
            _ => (false, false),
        })
    }

    fn require_exclusive_receiver(
        &mut self,
        object: &Expr,
        object_ty: Option<&TypeKind>,
        method: &str,
    ) {
        let Some(object_ty) = object_ty else {
            return;
        };
        let (_, exclusive_receiver_is_explicit) =
            self.explicit_method_receiver_capabilities(object_ty, method);
        let object_is_exclusive_reference = matches!(
            self.resolve_type_aliases(object_ty),
            TypeKind::MutRef { .. }
        );
        // A shared reference receiver itself (`r.bump()`) is reported by the
        // receiver compatibility check of the call.
        let object_is_shared_reference = matches!(
            self.resolve_type_aliases(object_ty),
            TypeKind::Ref { .. }
        );
        if exclusive_receiver_is_explicit
            && !object_is_exclusive_reference
            && !object_is_shared_reference
            && !self.is_exclusive_receiver_place(object)
        {
            let message = match self.shared_reference_root(object) {
                Some(root) => format!(
                    "method `{method}` takes an exclusive receiver (`&Self!`), but `{root}` is a shared reference; take `&value!` to change the value"
                ),
                None => "exclusive receiver requires a mutable local variable or parameter".to_string(),
            };
            self.push_error(object.span, "S07", message);
        }
        if exclusive_receiver_is_explicit
            && !object_is_exclusive_reference
            && !self.receiver_has_slot_storage(object)
        {
            self.push_error(
                object.span,
                "S14",
                "exclusive receiver requires value-slot storage; narrow C fields and bitfields cannot back safe references".to_string(),
            );
        }
    }

    /// The name of the shared reference a receiver place is reached through
    /// (`r` in `r.w`, `r[0]`, `r` itself), if any.
    fn shared_reference_root(&self, expr: &Expr) -> Option<String> {
        match &expr.node {
            ExprKind::Group(inner) => self.shared_reference_root(inner),
            ExprKind::Field { object, .. } | ExprKind::Index { object, .. } => self.shared_reference_root(object),
            ExprKind::Ident(name) => self
                .resolve_symbol(name)
                .and_then(|symbol| symbol.ty)
                .filter(|ty| matches!(self.resolve_type_aliases(ty), TypeKind::Ref { .. }))
                .map(|_| name.clone()),
            _ => None,
        }
    }

    fn receiver_has_slot_storage(&self, expr: &Expr) -> bool {
        let ExprKind::Field { object, name } = &expr.node else {
            return match &expr.node {
                ExprKind::Group(inner) => self.receiver_has_slot_storage(inner),
                _ => true,
            };
        };
        let Some(aggregate) = self.receiver_place_type(object) else {
            return true;
        };
        let aggregate = self.resolve_type_aliases(&aggregate);
        let aggregate_name = super::declare::type_kind_base_name(&aggregate);
        if !self.repr_c_structs.contains(&aggregate_name) {
            return true;
        }
        if self
            .struct_field_bit_widths
            .get(&aggregate_name)
            .is_some_and(|fields| {
                fields
                    .iter()
                    .any(|(field, width)| field == name && width.is_some())
            })
        {
            return false;
        }
        self.receiver_place_type(expr).is_some_and(|ty| {
            matches!(
                self.resolve_type_aliases(&ty),
                TypeKind::Int64
                    | TypeKind::Uint64
                    | TypeKind::Isize
                    | TypeKind::Usize
                    | TypeKind::Float64
                    | TypeKind::RawPtr { .. }
                    | TypeKind::CFn { .. }
            )
        })
    }

    fn is_exclusive_receiver_place(&self, expr: &Expr) -> bool {
        match &expr.node {
            ExprKind::Group(inner) => self.is_exclusive_receiver_place(inner),
            // A field reached through a shared level of an object's chain
            // (`h.rr.s` with `h.rr: &RW!`, `g.r.s` with `g.r: &W`) is shared
            // (C20eq review).
            ExprKind::Field { object, name } => {
                self.is_exclusive_receiver_place(object)
                    && !self.receiver_field_is_const(object, name)
                    && !self.object_reaches_shared_storage(object)
            }
            // A mutable binding of a value, or any binding of an exclusive
            // reference (`const r = &o!; r.w.set(1)`). A shared reference
            // never is: `r.w.set(1)` through `r: &O` wrote into a value the
            // caller only lent (C8, 2026-12-13).
            // An exclusive reference to a shared one (`r: &RW!` with `type
            // RW = &W`) reaches its fields shared (plan C20eu).
            ExprKind::Ident(name) => self.resolve_symbol(name).is_some_and(|symbol| {
                match symbol.ty.as_ref().map(|ty| self.resolve_type_aliases(ty)) {
                    Some(TypeKind::Ref { .. }) => false,
                    Some(ty @ TypeKind::MutRef { .. }) => !self.reference_chain_has_shared_level(&ty),
                    _ => matches!(
                        symbol.kind,
                        SymbolKind::Variable { mutable: true } | SymbolKind::Parameter
                    ),
                }
            }),
            // An element of a fixed array place (`sa[0].push_str(..)`), or
            // of one reached through `&[T; N]!` (plan item 53).
            ExprKind::Index { object, indices } if indices.len() == 1 => {
                match self.assignment_operand_type(object).map(|ty| self.resolve_type_aliases(&ty)) {
                    Some(TypeKind::Array { .. }) => self.is_exclusive_receiver_place(object),
                    Some(TypeKind::MutRef { inner }) => {
                        matches!(self.resolve_type_aliases(&inner.node), TypeKind::Array { .. })
                    }
                    _ => false,
                }
            }
            _ => false,
        }
    }

    fn receiver_field_is_const(&self, object: &Expr, field: &str) -> bool {
        let Some(object_ty) = self.receiver_place_type(object) else {
            return false;
        };
        let resolved = self.resolve_type_aliases(&object_ty);
        let type_name = super::declare::type_kind_base_name(&resolved);
        self.struct_const_fields
            .get(&type_name)
            .is_some_and(|fields| fields.contains(field))
    }

    fn receiver_place_type(&self, expr: &Expr) -> Option<TypeKind> {
        match &expr.node {
            ExprKind::Ident(name) => self.resolve_symbol(name).and_then(|symbol| symbol.ty),
            ExprKind::Group(inner) => self.receiver_place_type(inner),
            ExprKind::Field { object, name } => {
                let object_ty = self.receiver_place_type(object)?;
                let resolved = self.resolve_type_aliases(&object_ty);
                let aggregate_ty = match resolved {
                    TypeKind::Ref { inner } | TypeKind::MutRef { inner } => {
                        self.resolve_type_aliases(&inner.node)
                    }
                    other => other,
                };
                let TypeKind::Named {
                    name: struct_name,
                    type_args,
                } = aggregate_ty
                else {
                    return None;
                };
                let field_ty = self
                    .struct_defs
                    .get(&struct_name)?
                    .iter()
                    .find(|(field_name, _)| field_name == name)
                    .map(|(_, field_ty)| field_ty.clone())?;
                let generic_params = self
                    .struct_generic_params
                    .get(&struct_name)
                    .cloned()
                    .unwrap_or_default();
                if generic_params.is_empty() || type_args.is_empty() {
                    Some(field_ty)
                } else {
                    let substitution = generic_params
                        .iter()
                        .zip(type_args.iter())
                        .map(|(parameter, argument)| (parameter.clone(), argument.node.clone()))
                        .collect();
                    Some(substitute_type_kind(&field_ty, &substitution))
                }
            }
            _ => None,
        }
    }

    /// Whether an exclusive reference type (`&T!`) can stand for a shared
    /// one (`&T`) without a conversion: their runtime layouts agree. A
    /// shared `str` view (`&str`, also `&&str`) is two slots `{ptr, len}`,
    /// while `&str!` is the address of a `str` variable (D-030).
    /// A reference to a type parameter has no known layout (`&T` is a view
    /// for `T = str`): generic bodies are checked once, so it never lends.
    fn exclusive_lends_as_shared(&self, shared: &TypeKind, exclusive: &TypeKind) -> bool {
        let shared = self.resolve_type_aliases(shared);
        let exclusive = self.resolve_type_aliases(exclusive);
        !self.reference_chain_reaches_type_parameter(&shared)
            && !self.reference_chain_reaches_type_parameter(&exclusive)
            && crate::runtime_layout::runtime_value_layout(&shared)
                == crate::runtime_layout::runtime_value_layout(&exclusive)
    }

    /// Whether `&X` for this `X` is, or in some specialization may be, the
    /// value of `X` rather than a pointer to it: a `str` view (`str`,
    /// `&str`, D-030), a reference chain ending in `str` (`&(&str!)` is the
    /// `&str!` itself), or a reference chain ending in a type parameter.
    fn pointee_may_be_str_view(&self, pointee: &TypeKind) -> bool {
        let pointee = self.resolve_type_aliases(pointee);
        crate::evaluation::is_string_view_type(&pointee)
            || self.reference_chain_reaches_type_parameter(&pointee)
    }

    /// Mark the latest annotation of `expr` as a `&X!` lent as `&X` that
    /// may need the view loaded (see `exclusive_view_lend`).
    fn mark_exclusive_view_lend(&mut self, expr: &Expr) {
        let lent = expr.span;
        if let Some(annotation) = self
            .annotated_exprs
            .iter_mut()
            .rev()
            .find(|annotation| annotation.span == lent)
        {
            annotation.exclusive_view_lend = true;
        }
    }

    /// Whether elements typed `current` (`&X!`) become `shared` (`&X`, the
    /// same `X`): each element then lends as an argument does.
    fn exclusive_elements_lend_as(&self, current: &TypeKind, shared: &TypeKind) -> bool {
        match (self.resolve_type_aliases(current), self.resolve_type_aliases(shared)) {
            (TypeKind::MutRef { inner: exclusive }, TypeKind::Ref { inner: shared }) => {
                self.types_have_same_exact_runtime_shape(&shared.node, &exclusive.node)
            }
            _ => false,
        }
    }

    /// The expression inside parentheses.
    fn view_lend_target(expr: &Expr) -> &Expr {
        match &expr.node {
            ExprKind::Group(inner) => Self::view_lend_target(inner),
            _ => expr,
        }
    }

    /// Whether the references of `ty` end in a type parameter (`&T`,
    /// `&&T!`): the part of a reference type that decides its layout.
    fn reference_chain_reaches_type_parameter(&self, ty: &TypeKind) -> bool {
        match ty {
            TypeKind::Ref { inner } | TypeKind::MutRef { inner } => {
                self.reference_chain_reaches_type_parameter(&self.resolve_type_aliases(&inner.node))
            }
            // A scoped parameter first: `fn d[T]` beside a `struct T` (or
            // `fn d[String]`) names the parameter, not the visible type.
            TypeKind::Named { name, type_args }
                if type_args.is_empty()
                    && self.current_generic_params.iter().any(|params| params.contains(name)) =>
            {
                true
            }
            other => self.is_unresolved_type_parameter(other),
        }
    }

    /// A result value for a declared result (a function value's, a
    /// closure body's). Results flow out, so a `&T!` lends as `&T` (when
    /// the layouts agree, see `exclusive_lends_as_shared`) at the top, in
    /// array elements and in the result of a function type; function
    /// parameters, pointees and type arguments match exactly (C20ev: `||
    /// clear` for `fn() fn(&String) usize`).
    fn result_lends_as(&self, expected: &TypeKind, actual: &TypeKind) -> bool {
        let expected = self.resolve_type_aliases(expected);
        let actual = self.resolve_type_aliases(actual);
        match (&expected, &actual) {
            (TypeKind::Ref { inner: shared }, TypeKind::MutRef { inner: exclusive }) => {
                self.exclusive_lends_as_shared(&expected, &actual)
                    && self.types_have_same_exact_runtime_shape(&shared.node, &exclusive.node)
            }
            (
                TypeKind::Array { elem_ty: expected_elem, len: expected_len },
                TypeKind::Array { elem_ty: actual_elem, len: actual_len },
            ) => expected_len == actual_len && self.result_lends_as(&expected_elem.node, &actual_elem.node),
            (
                TypeKind::Fn { params: expected_params, return_ty: expected_return },
                TypeKind::Fn { params: actual_params, return_ty: actual_return },
            ) => {
                expected_params.len() == actual_params.len()
                    && expected_params
                        .iter()
                        .zip(actual_params)
                        .all(|(expected, actual)| self.types_have_same_exact_runtime_shape(&expected.node, &actual.node))
                    && self.result_lends_as(&expected_return.node, &actual_return.node)
            }
            _ => self.types_have_same_exact_runtime_shape(&expected, &actual),
        }
    }

    /// `types_have_same_runtime_shape` with every `&T`/`&T!` matching
    /// exactly, at any depth.
    pub(super) fn types_have_same_exact_runtime_shape(&self, expected: &TypeKind, actual: &TypeKind) -> bool {
        self.types_have_same_runtime_shape(expected, actual)
            && self.reference_mutability_mismatch(expected, actual).is_none()
    }

    fn types_have_same_runtime_shape(&self, expected: &TypeKind, actual: &TypeKind) -> bool {
        let expected = self.resolve_type_aliases(expected);
        let actual = self.resolve_type_aliases(actual);
        match (&expected, &actual) {
            (TypeKind::Str, TypeKind::Ref { inner }) | (TypeKind::Ref { inner }, TypeKind::Str)
                if matches!(inner.node, TypeKind::Str) =>
            {
                true
            }
            (
                TypeKind::Named {
                    name: expected_name,
                    type_args: expected_args,
                },
                TypeKind::Named {
                    name: actual_name,
                    type_args: actual_args,
                },
            ) => {
                expected_name == actual_name
                    && expected_args.len() == actual_args.len()
                    && expected_args
                        .iter()
                        .zip(actual_args)
                        .all(|(expected, actual)| {
                            self.types_have_same_runtime_shape(&expected.node, &actual.node)
                        })
            }
            (TypeKind::Ref { inner: expected }, TypeKind::Ref { inner: actual })
            | (TypeKind::Ref { inner: expected }, TypeKind::MutRef { inner: actual })
            | (TypeKind::MutRef { inner: expected }, TypeKind::MutRef { inner: actual })
            | (TypeKind::Slice { elem_ty: expected }, TypeKind::Slice { elem_ty: actual })
            | (
                TypeKind::FlexibleArray { elem_ty: expected },
                TypeKind::FlexibleArray { elem_ty: actual },
            ) => self.types_have_same_runtime_shape(&expected.node, &actual.node),
            // Inside a reference or generic argument a pointer's access is
            // invariant: `&*u8` must not reach a `*u8!`.
            (
                TypeKind::RawPtr { inner: expected, exclusive: expected_exclusive },
                TypeKind::RawPtr { inner: actual, exclusive: actual_exclusive },
            ) => {
                expected_exclusive == actual_exclusive
                    && self.types_have_same_runtime_shape(&expected.node, &actual.node)
            }
            (
                TypeKind::Array {
                    elem_ty: expected,
                    len: expected_len,
                },
                TypeKind::Array {
                    elem_ty: actual,
                    len: actual_len,
                },
            ) => {
                expected_len == actual_len
                    && self.types_have_same_runtime_shape(&expected.node, &actual.node)
            }
            (
                TypeKind::Fn {
                    params: expected_params,
                    return_ty: expected_return,
                },
                TypeKind::Fn {
                    params: actual_params,
                    return_ty: actual_return,
                },
            )
            | (
                TypeKind::CFn {
                    params: expected_params,
                    return_ty: expected_return,
                },
                TypeKind::CFn {
                    params: actual_params,
                    return_ty: actual_return,
                },
            ) => {
                expected_params.len() == actual_params.len()
                    && expected_params
                        .iter()
                        .zip(actual_params)
                        .all(|(expected, actual)| {
                            self.types_have_same_runtime_shape(&expected.node, &actual.node)
                        })
                    && self
                        .types_have_same_runtime_shape(&expected_return.node, &actual_return.node)
            }
            (
                TypeKind::Dyn {
                    trait_name: expected,
                },
                TypeKind::Dyn { trait_name: actual },
            ) => expected == actual,
            _ => std::mem::discriminant(&expected) == std::mem::discriminant(&actual),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn validate_foreign_attributes(
        &mut self,
        name: &str,
        generic_params: &[String],
        params: &[Param],
        return_ty: &Type,
        body: &Option<Block>,
        attributes: &[Attribute],
        is_public: bool,
        c_variadic: bool,
        item_span: Span,
    ) {
        let mut syscall_attr: Option<&Attribute> = None;
        let mut api_attr: Option<&Attribute> = None;
        let mut export_attr: Option<&Attribute> = None;
        let mut test_attr: Option<&Attribute> = None;

        for attr in attributes {
            match attr.name.as_str() {
                "syscall" => syscall_attr = Some(attr),
                "api" => api_attr = Some(attr),
                "export" => export_attr = Some(attr),
                "test" => test_attr = Some(attr),
                _ => {}
            }
        }

        if syscall_attr.is_some() && api_attr.is_some() {
            let span = api_attr.unwrap().span;
            self.push_error(
                span,
                "S06",
                "cannot combine @syscall and @api on the same function".to_string(),
            );
        }

        if let Some(attr) = syscall_attr {
            self.validate_syscall_attr(attr);
            if params.len() > 6 {
                self.push_error(
                    item_span,
                    "S14",
                    format!(
                        "@syscall function `{name}` has {} parameters; x86_64 syscalls support at most 6",
                        params.len()
                    ),
                );
            }
            if !generic_params.is_empty() {
                self.push_error(
                    item_span,
                    "S14",
                    format!("@syscall function `{name}` cannot be generic"),
                );
            }
            for param in params {
                if !syscall_abi_type(&param.ty.node, false) {
                    self.push_error(
                        param.ty.span,
                        "S14",
                        format!(
                            "@syscall function `{name}` has unsupported parameter type `{}`",
                            param.ty.node
                        ),
                    );
                }
            }
            if !syscall_abi_type(&return_ty.node, true) {
                self.push_error(
                    return_ty.span,
                    "S14",
                    format!(
                        "@syscall function `{name}` has unsupported return type `{}`",
                        return_ty.node
                    ),
                );
            }
        }

        if let Some(attr) = api_attr {
            self.validate_api_attr(attr);
            if body.is_some() {
                self.push_error(
                    item_span,
                    "S06",
                    format!("@api function `{name}` must be a bodyless declaration ending in `;`"),
                );
            }
            self.validate_ffi_signature(
                name,
                generic_params,
                params,
                return_ty,
                item_span,
                c_variadic,
            );
        }

        if let Some(attr) = export_attr {
            self.validate_export_attr(attr);
            if api_attr.is_some() || syscall_attr.is_some() {
                self.push_error(
                    attr.span,
                    "S06",
                    "@export cannot be combined with @api or @syscall".to_string(),
                );
            }
            if body.is_none() {
                self.push_error(
                    item_span,
                    "S06",
                    format!("@export function `{name}` must have a Quazi body"),
                );
            }
            if !is_public {
                self.push_error(
                    item_span,
                    "S06",
                    format!("@export function `{name}` must be declared `pub`"),
                );
            }
            self.validate_ffi_signature(name, generic_params, params, return_ty, item_span, false);
        }

        if let Some(attr) = test_attr {
            if !attr.args.is_empty() {
                self.push_error(attr.span, "S06", "@test takes no arguments".to_string());
            }
            if body.is_none() {
                self.push_error(
                    item_span,
                    "S06",
                    format!("@test function `{name}` must have a body"),
                );
            }
            if name == "main" {
                self.push_error(
                    item_span,
                    "S06",
                    "@test function cannot be named `main`; that name is reserved for the test harness"
                        .to_string(),
                );
            }
            if !generic_params.is_empty()
                || !params.is_empty()
                || !matches!(return_ty.node, TypeKind::Void)
            {
                self.push_error(
                    item_span,
                    "S06",
                    format!("@test function `{name}` must have signature `fn {name}() void`"),
                );
            }
            if syscall_attr.is_some() || api_attr.is_some() || export_attr.is_some() {
                self.push_error(
                    attr.span,
                    "S06",
                    "@test cannot be combined with FFI attributes".to_string(),
                );
            }
        }
    }

    fn validate_syscall_attr(&mut self, attr: &Attribute) {
        let ok = match attr.args.as_slice() {
            [AttrArg::Positional(AttrVal::Str(_))] => true,
            [AttrArg::Positional(AttrVal::Int(n))] => *n <= u16::MAX as u64,
            _ => false,
        };

        if !ok {
            self.push_error(
                attr.span,
                "S06",
                "invalid @syscall attribute (use @syscall(\"name\") or @syscall(number))"
                    .to_string(),
            );
        }
    }

    fn validate_api_attr(&mut self, attr: &Attribute) {
        let ok = matches!(
            attr.args.as_slice(),
            [] | [AttrArg::Positional(AttrVal::Str(_))]
        );
        if !ok {
            self.push_error(
                attr.span,
                "S06",
                "invalid @api attribute (use @api or @api(\"symbol\"))".to_string(),
            );
        }
    }

    fn validate_export_attr(&mut self, attr: &Attribute) {
        let ok = match attr.args.as_slice() {
            [] => true,
            [AttrArg::Positional(AttrVal::Str(symbol))] => !symbol.is_empty(),
            _ => false,
        };
        if !ok {
            self.push_error(
                attr.span,
                "S06",
                "invalid @export attribute (use @export or @export(\"symbol\"))".to_string(),
            );
        }
    }

    /// Why a `str` operation is missing: indexing, slicing and the methods
    /// of `str` are defined by the prelude, which `std = false` omits.
    fn prelude_hint(&self, receiver: &TypeKind) -> &'static str {
        if matches!(receiver, TypeKind::Str) && self.resolve_symbol("str.index").is_none() {
            "; `str` operations come from the prelude, which `std = false` omits (read bytes with an `@intrinsic(\"quazi.str.byte_at\")` declaration)"
        } else {
            ""
        }
    }

    fn validate_ffi_signature(
        &mut self,
        name: &str,
        generic_params: &[String],
        params: &[Param],
        return_ty: &Type,
        span: Span,
        c_variadic: bool,
    ) {
        if !generic_params.is_empty() {
            self.push_error(
                span,
                "S14",
                format!("FFI function `{name}` cannot be generic"),
            );
        }
        if params.iter().any(|p| p.variadic) {
            self.push_error(
                span,
                "S14",
                format!("Quazi-style variadics are not supported in FFI function `{name}`; use bare `...` for C variadics"),
            );
        }
        for param in params {
            let resolved = self.resolve_type_aliases(&param.ty.node);
            let supported = ffi_primitive(&resolved)
                || matches!(
                    &resolved,
                    TypeKind::Named { name, type_args }
                        if type_args.is_empty()
                            && self.repr_c_structs.contains(name)
                            && !self.flexible_array_structs.contains(name)
                );
            if !supported || matches!(resolved, TypeKind::Void) {
                self.push_error(
                    param.ty.span,
                    "S14",
                    format!(
                        "FFI parameter `{}` in `{name}` has unsupported C ABI type `{}`",
                        param.name, param.ty.node
                    ),
                );
            }
        }
        let resolved_return = self.resolve_type_aliases(&return_ty.node);
        // `!` crosses as a C `void` function that never returns
        // (`_Noreturn` / `[[noreturn]]`), e.g. `abort` or `exit`.
        let return_supported = ffi_primitive(&resolved_return)
            || matches!(resolved_return, TypeKind::Never)
            || matches!(
                &resolved_return,
                TypeKind::Named { name, type_args }
                    if type_args.is_empty()
                        && self.repr_c_structs.contains(name)
                        && !self.flexible_array_structs.contains(name)
            );
        if !return_supported {
            self.push_error(
                return_ty.span,
                "S14",
                format!(
                    "FFI function `{name}` has unsupported C ABI return type `{}`",
                    return_ty.node
                ),
            );
        }
        let _ = c_variadic;
    }

    pub(super) fn type_check_block(
        &mut self,
        block: &Block,
        expected_return: Option<&TypeKind>,
        checkpoint: &mut dyn FnMut() -> Result<(), crate::cancel::Cancelled>,
    ) -> Result<bool, crate::cancel::Cancelled> {
        self.enter_scope();
        let mut reachable = true;
        let mut guaranteed_return = false;

        for stmt in &block.stmts {
            if !reachable {
                // Keep type pass clean: dead-code diagnostics are emitted in dedicated pass.
                continue;
            }

            if self.type_check_stmt(stmt, expected_return, checkpoint)? {
                reachable = false;
                guaranteed_return = true;
            }
        }

        self.exit_scope_collect();
        Ok(guaranteed_return)
    }

    pub(super) fn type_check_stmt(
        &mut self,
        stmt: &Stmt,
        expected_return: Option<&TypeKind>,
        checkpoint: &mut dyn FnMut() -> Result<(), crate::cancel::Cancelled>,
    ) -> Result<bool, crate::cancel::Cancelled> {
        let terminal = self.type_check_stmt_inner(stmt, expected_return, checkpoint)?;
        if terminal {
            self.terminal_statements
                .insert((stmt.span.start, stmt.span.end));
        }
        Ok(terminal)
    }

    fn type_check_stmt_inner(
        &mut self,
        stmt: &Stmt,
        expected_return: Option<&TypeKind>,
        checkpoint: &mut dyn FnMut() -> Result<(), crate::cancel::Cancelled>,
    ) -> Result<bool, crate::cancel::Cancelled> {
        checkpoint()?;
        Ok(match &stmt.node {
            StmtKind::Var {
                name,
                value,
                ty,
                attributes,
                ..
            } => {
                let declared_ty = ty.as_ref().map(|t| t.node.clone());
                let value_eval = value
                    .as_ref()
                    .map(|v| self.type_check_expr_expected(v, true, declared_ty.as_ref()))
                    .unwrap_or_default();

                if value_eval.ty.as_ref().is_some_and(|value_ty| {
                    matches!(
                        self.resolve_type_aliases(value_ty),
                        TypeKind::Ref { ref inner } | TypeKind::MutRef { ref inner }
                            if !matches!(inner.node, TypeKind::Str)
                    )
                }) && value
                    .as_ref()
                    .is_some_and(|value| !is_lexical_reference_expr(value))
                {
                    self.push_error(
                        stmt.span,
                        "S10",
                        format!(
                            "shared reference `{name}` must be initialized directly from a local, parameter, or existing reference"
                        ),
                    );
                }

                if declared_ty
                    .as_ref()
                    .or(value_eval.ty.as_ref())
                    .is_some_and(contains_nested_non_string_reference)
                {
                    self.push_error(
                        stmt.span,
                        "S10",
                        format!(
                            "variable `{name}` cannot hold a reference inside a C flexible array member or a C callback result: the borrow checker cannot see through C storage"
                        ),
                    );
                }
                if declared_ty
                    .as_ref()
                    .or(value_eval.ty.as_ref())
                    .is_some_and(|ty| self.unsupported_function_value(&self.resolve_type_aliases(ty)))
                {
                    self.push_error(
                        stmt.span,
                        "S10",
                        format!(
                            "variable `{name}` cannot store a Quazi function value inside an aggregate: a closure environment cannot live in a C function pointer type or a C flexible array member"
                        ),
                    );
                }
                if let (Some(ann), Some(val)) = (&declared_ty, &value_eval.ty) {
                    self.request_dyn_vtable_specializations(ann, val);
                    if let Some(v) = value.as_ref() {
                        let prev_allow = std::mem::replace(&mut self.allowing_variadic_buffer_binding, true);
                        let compat = self.check_expr_compat(v, ann, val);
                        self.allowing_variadic_buffer_binding = prev_allow;
                        if !compat
                            || (!is_template_operator(v) && self.concrete_value_as_type_parameter(ann, val))
                        {
                            self.push_error(
                                stmt.span,
                                "S01",
                                format!("type mismatch: declared {}, got {}{}", ann, val, self.dyn_impl_target_note(ann, val)),
                            );
                        }
                    } else if !self.types_compatible(ann, val) {
                        self.push_error(
                            stmt.span,
                            "S01",
                            format!("type mismatch: declared {}, got {}{}", ann, val, self.dyn_impl_target_note(ann, val)),
                        );
                    }
                }

                self.declare(
                    name.clone(),
                    Symbol {
                        kind: SymbolKind::Variable { mutable: true },
                        span: stmt.span,
                        ty: declared_ty.or(value_eval.ty),
                        params: vec![],
                        used: false,
                        initialized: value.is_some(),
                        is_import: false,
                        import_path: None,
                        const_value: None,
                        variadic: false,
                        attributes: self.local_attributes(attributes, value.as_ref()),
                        public: false,
                        unsafe_fn: false,
                        generic_params: vec![],
                    },
                );
                false
            }
            StmtKind::Const {
                name,
                value,
                ty,
                attributes,
                ..
            } => {
                let declared_ty = ty.as_ref().map(|t| t.node.clone());
                let value_eval = self.type_check_expr_expected(value, true, declared_ty.as_ref());
                if let (Some(declared), Some(actual)) = (&declared_ty, &value_eval.ty) {
                    self.request_dyn_vtable_specializations(declared, actual);
                }
                if value_eval.ty.as_ref().is_some_and(|value_ty| {
                    matches!(
                        self.resolve_type_aliases(value_ty),
                        TypeKind::Ref { ref inner } | TypeKind::MutRef { ref inner }
                            if !matches!(inner.node, TypeKind::Str)
                    )
                }) && !is_lexical_reference_expr(value)
                {
                    self.push_error(
                        stmt.span,
                        "S10",
                        format!(
                            "shared reference `{name}` must be initialized directly from a local, parameter, or existing reference"
                        ),
                    );
                }
                if declared_ty
                    .as_ref()
                    .or(value_eval.ty.as_ref())
                    .is_some_and(contains_nested_non_string_reference)
                {
                    self.push_error(
                        stmt.span,
                        "S10",
                        format!(
                            "constant `{name}` cannot hold a reference inside a C flexible array member or a C callback result: the borrow checker cannot see through C storage"
                        ),
                    );
                }
                if declared_ty
                    .as_ref()
                    .or(value_eval.ty.as_ref())
                    .is_some_and(|ty| self.unsupported_function_value(&self.resolve_type_aliases(ty)))
                {
                    self.push_error(
                        stmt.span,
                        "S10",
                        format!(
                            "constant `{name}` cannot store a Quazi function value inside an aggregate: a closure environment cannot live in a C function pointer type or a C flexible array member"
                        ),
                    );
                }

                if let (Some(ann), Some(val)) = (&declared_ty, &value_eval.ty) {
                    let prev_allow = std::mem::replace(&mut self.allowing_variadic_buffer_binding, true);
                    let compat = self.check_expr_compat(value, ann, val);
                    self.allowing_variadic_buffer_binding = prev_allow;
                    if !compat
                        || (!is_template_operator(value) && self.concrete_value_as_type_parameter(ann, val))
                    {
                        self.push_error(
                            stmt.span,
                            "S01",
                            format!("type mismatch: declared {}, got {}{}", ann, val, self.dyn_impl_target_note(ann, val)),
                        );
                    }
                }

                // `const a: f64 = 3` holds the float 3.0 (C20fq).
                let const_value = match (value_eval.const_value, &declared_ty) {
                    (Some(constant), Some(declared)) => Some(self.float_slot_constant(constant, value, declared)),
                    (constant, _) => constant,
                };
                self.declare(
                    name.clone(),
                    Symbol {
                        kind: SymbolKind::Variable { mutable: false },
                        span: stmt.span,
                        ty: declared_ty.or(value_eval.ty.clone()),
                        params: vec![],
                        used: false,
                        initialized: true,
                        is_import: false,
                        import_path: None,
                        const_value,
                        variadic: false,
                        attributes: self.local_attributes(attributes, Some(value)),
                        public: false,
                        unsafe_fn: false,
                        generic_params: vec![],
                    },
                );
                false
            }
            StmtKind::Return(expr) => {
                match (expected_return, expr) {
                    (Some(expected), Some(return_expr)) => {
                        let returns_reference = matches!(self.resolve_type_aliases(expected), TypeKind::Ref { ref inner }
                            if !matches!(inner.node, TypeKind::Str));
                        if !returns_reference && address_of_ident(return_expr).is_some() {
                            self.push_error(
                                return_expr.span,
                                "S10",
                                "cannot return the address of a stack local; return an owned value"
                                    .to_string(),
                            );
                        }
                        let actual = self
                            .type_check_expr_expected(return_expr, true, Some(expected))
                            .ty;
                        // Checked after typing, so calls' argument types are known.
                        if returns_reference && !self.is_parameter_reference(return_expr) {
                            self.push_error(
                                return_expr.span,
                                "S10",
                                "a returned reference must be a reference parameter, `&parameter.field` reached through one, or a reference-returning call whose reference arguments are such; its caller then keeps the borrowed argument alive"
                                    .to_string(),
                            );
                        }
                        if let Some(actual) = actual
                            && (!self.check_expr_compat(return_expr, expected, &actual)
                                || (!is_template_operator(return_expr) && self.concrete_value_as_type_parameter(expected, &actual)))
                        {
                            self.push_error(
                                stmt.span,
                                "S01",
                                format!(
                                    "return type mismatch: expected {}, got {}{}",
                                    expected,
                                    actual,
                                    self.dyn_impl_target_note(expected, &actual)
                                ),
                            );
                        }
                    }
                    (Some(expected), None) => {
                        if !matches!(expected, TypeKind::Void) {
                            self.push_error(
                                stmt.span,
                                "S01",
                                format!("return type mismatch: expected {}, got void", expected),
                            );
                        }
                    }
                    (None, Some(return_expr)) => {
                        self.type_check_expr(return_expr, true);
                    }
                    (None, None) => {}
                }
                true
            }
            StmtKind::If {
                condition,
                then_block,
                else_if,
                else_block,
            } => self.type_check_if_initialization(
                condition,
                then_block,
                else_if,
                else_block.as_ref(),
                expected_return,
                checkpoint,
            )?,
            StmtKind::For { kind, body } => {
                self.enter_scope();
                match kind {
                    ForLoop::Cond { condition } => {
                        let terminal = self.type_check_loop_initialization(
                            body,
                            condition.as_ref(),
                            None,
                            false,
                            expected_return,
                            checkpoint,
                        )?;
                        self.exit_scope_collect();
                        return Ok(terminal);
                    }
                    ForLoop::CStyle {
                        init,
                        condition,
                        update,
                    } => {
                        if let Some(init_stmt) = init {
                            self.type_check_stmt(init_stmt, expected_return, checkpoint)?;
                        }
                        let terminal = self.type_check_loop_initialization(
                            body,
                            condition.as_ref(),
                            update.as_ref(),
                            false,
                            expected_return,
                            checkpoint,
                        )?;
                        self.exit_scope_collect();
                        return Ok(terminal);
                    }
                    ForLoop::Each {
                        vars,
                        var_spans,
                        iter,
                    } => {
                        let loop_var_ty = match iter {
                            ForIter::Range { start, end, .. } => {
                                let start_eval = self.type_check_expr(start, true);
                                let end_eval = self.type_check_expr(end, true);
                                if let Some(t) = &start_eval.ty
                                    && !Self::is_integer(t)
                                {
                                    self.push_error(
                                        start.span,
                                        "S01",
                                        format!(
                                            "for range start must be an integer type, got {}",
                                            t
                                        ),
                                    );
                                }
                                if let Some(t) = &end_eval.ty
                                    && !Self::is_integer(t)
                                {
                                    self.push_error(
                                        end.span,
                                        "S01",
                                        format!("for range end must be an integer type, got {}", t),
                                    );
                                }
                                // `0..n` counts in the type of `n`: a literal
                                // bound takes the other bound's type, which it
                                // must fit; of two values one type must hold
                                // the other's (`m8(250)..300` counted a `u8`
                                // to 299, plan C20kf).
                                match (start_eval.ty, end_eval.ty) {
                                    (Some(first), Some(last)) => {
                                        let joined = self.joined_integer_type(
                                            (&first, self.integer_source(start)),
                                            (&last, self.integer_source(end)),
                                        );
                                        if joined.is_none() && self.integers_differ(&first, &last) {
                                            self.push_error(
                                                end.span,
                                                "S01",
                                                format!(
                                                    "for range bounds have different types {first} and {last}; convert one explicitly with `as`"
                                                ),
                                            );
                                        }
                                        let counter = joined.unwrap_or(first);
                                        self.type_untyped_integer(start, &counter);
                                        self.type_untyped_integer(end, &counter);
                                        counter
                                    }
                                    (first, last) => first.or(last).unwrap_or(TypeKind::Int32),
                                }
                            }
                            ForIter::Iter(expr) => {
                                let iter_eval = self.type_check_expr(expr, true);
                                let resolved_iter_eval_ty = iter_eval
                                    .ty
                                    .as_ref()
                                    .map(|t| self.resolve_type_aliases(t));
                                let iter_ty = resolved_iter_eval_ty.as_ref().map(|t| {
                                    if let TypeKind::Ref { inner } | TypeKind::MutRef { inner } = t
                                    {
                                        self.resolve_type_aliases(&inner.node)
                                    } else {
                                        t.clone()
                                    }
                                });
                                let iterator_item =
                                    iter_ty.as_ref().and_then(|ty| self.iterator_item_type(ty));
                                if iterator_item.is_some()
                                    && let Some(ref inner_ty @ TypeKind::Named { ref name, ref type_args }) =
                                        iter_ty
                                {
                                    let declared_leaf =
                                        name.rsplit('.').next().unwrap_or(name.as_str());
                                    let mut reported_receiver_error = false;
                                    for method in ["has_next", "next"] {
                                        let (shared_ok, exclusive_ok) = self
                                            .explicit_method_receiver_capabilities(inner_ty, method);
                                        let consuming = self
                                            .consuming_receiver_methods
                                            .contains(&format!("{name}.{method}"))
                                            || self
                                                .consuming_receiver_methods
                                                .contains(&format!("{declared_leaf}.{method}"));
                                        if !reported_receiver_error {
                                            if consuming {
                                                self.push_error(
                                                    expr.span,
                                                    "S07",
                                                    format!(
                                                        "iterator method `{method}` takes `self` by value, which a `for` loop cannot call repeatedly; declare `self: &Self!` (or `self: &Self`)"
                                                    ),
                                                );
                                                reported_receiver_error = true;
                                            } else if matches!(
                                                resolved_iter_eval_ty,
                                                Some(TypeKind::Ref { .. })
                                            ) || self.expr_dereferences_shared_reference(expr)
                                            {
                                                if !shared_ok {
                                                    let message = if exclusive_ok {
                                                        format!(
                                                            "method `{method}` takes an exclusive receiver (`&Self!`); call it through `&value!`, not a shared reference"
                                                        )
                                                    } else {
                                                        format!(
                                                            "method `{method}` takes `self` by value, so it cannot be called through a shared reference; declare `self: &Self` for a read-only method"
                                                        )
                                                    };
                                                    self.push_error(expr.span, "S07", message);
                                                    reported_receiver_error = true;
                                                }
                                            } else if matches!(
                                                resolved_iter_eval_ty,
                                                Some(TypeKind::MutRef { .. })
                                            ) && !shared_ok
                                                && !exclusive_ok
                                            {
                                                self.push_error(
                                                    expr.span,
                                                    "S07",
                                                    format!(
                                                        "method `{method}` takes `self` by value, so it cannot be called through a reference; call it on the value itself (it moves), or declare `self: &Self!` to change it in place"
                                                    ),
                                                );
                                                reported_receiver_error = true;
                                            }
                                        }
                                        if let Some(sym) = self
                                            .resolve_symbol(&format!("{name}.{method}"))
                                            .or_else(|| {
                                                self.resolve_symbol(&format!(
                                                    "{declared_leaf}.{method}"
                                                ))
                                            })
                                            && sym.unsafe_fn
                                            && self.unsafe_depth == 0
                                        {
                                            self.push_error(
                                                expr.span,
                                                "S11",
                                                format!(
                                                    "call to unsafe method `{name}.{method}` requires unsafe block or unsafe fn context"
                                                ),
                                            );
                                        }
                                    }
                                    let from = self
                                        .current_function
                                        .last()
                                        .cloned()
                                        .unwrap_or_else(|| "__program__".to_string());
                                    for method in ["has_next", "next"] {
                                        let base = format!("{name}.{method}");
                                        self.resolve_for_read(&base);
                                        let target = if type_args.is_empty() {
                                            base
                                        } else {
                                            // Only the loop calls them: request
                                            // the specialization like a method
                                            // call would (plan C20bm).
                                            let arguments: Vec<TypeKind> =
                                                type_args.iter().map(|arg| arg.node.clone()).collect();
                                            let mangled = mangle_monomorphized(&base, &arguments);
                                            if !self.has_monomorphization(&base, &arguments, &mangled) {
                                                let params = self.generic_params_for_function(&base);
                                                self.record_specialization_layout(&base, &params, &arguments);
                                                self.monomorphizations.push(MonomorphizationInfo {
                                                    fn_name: base.clone(),
                                                    type_args: arguments,
                                                    mangled_name: mangled.clone(),
                                                });
                                            }
                                            mangled
                                        };
                                        self.add_dependency_edge(DependencyKind::Call, &from, &target);
                                    }
                                }
                                // A trait object iterated through a shared
                                // reference cannot run `&Self!` methods.
                                if iterator_item.is_some()
                                    && let Some(TypeKind::Dyn { trait_name }) = &iter_ty
                                    && (matches!(resolved_iter_eval_ty, Some(TypeKind::Ref { .. }))
                                        || self.expr_dereferences_shared_reference(expr))
                                    && let Some(method) = ["has_next", "next"].into_iter().find(|method| {
                                        self.trait_method_signatures
                                            .get(trait_name.as_str())
                                            .and_then(|methods| methods.get(*method))
                                            .is_some_and(|signature| matches!(signature.params.first(), Some(TypeKind::MutRef { .. })))
                                    })
                                {
                                    self.push_error(
                                        expr.span,
                                        "S07",
                                        format!("method `{method}` takes an exclusive receiver (`&Self!`); call it through `&value!`, not a shared reference"),
                                    );
                                }
                                let prelude_array = iter_ty
                                    .as_ref()
                                    .map(|ty| self.resolve_type_aliases(ty))
                                    .and_then(|ty| match ty {
                                        TypeKind::Named { name, type_args }
                                            if name == "Array" && type_args.len() == 1 =>
                                        {
                                            Some(type_args[0].node.clone())
                                        }
                                        _ => None,
                                    });
                                if let Some(element) = &prelude_array {
                                    self.record_array_loop(expr, iter_eval.ty.as_ref(), element);
                                }
                                // A fixed array's loop variable copies each
                                // element in place: owning elements would be
                                // destroyed twice (by the loop and the array).
                                // `Copy` aggregates (D-045) are copied: the
                                // loop walks a copy of the array (plan C31).
                                if let Some(TypeKind::Array { elem_ty, .. }) = &iter_ty
                                    && crate::runtime_layout::runtime_move_kind(
                                        &self.resolve_type_aliases(&elem_ty.node),
                                    ) == crate::runtime_layout::MoveKind::Owned
                                    && !self.is_copy_type(&elem_ty.node)
                                {
                                    self.push_error(
                                        expr.span,
                                        "S10",
                                        format!(
                                            "cannot iterate over a fixed array of `{}` by value: its elements own resources; iterate it by index",
                                            elem_ty.node
                                        ),
                                    );
                                }
                                // A slice borrows its elements; only the
                                // function's own variadic tail owns them and
                                // may give each to the loop variable (plan
                                // item 49; a `[Tok]` parameter iterated by
                                // value freed the caller's elements).
                                if let Some(TypeKind::Slice { elem_ty }) = &iter_ty
                                    && crate::runtime_layout::runtime_move_kind(
                                        &self.resolve_type_aliases(&elem_ty.node),
                                    ) == crate::runtime_layout::MoveKind::Owned
                                    && !self.is_copy_type(&elem_ty.node)
                                    && !matches!(&expr.node, ExprKind::Ident(name)
                                        if self.resolve_symbol(name).is_some_and(|symbol| {
                                            symbol.kind == SymbolKind::Parameter && symbol.variadic
                                        }))
                                {
                                    self.push_error(
                                        expr.span,
                                        "S10",
                                        format!(
                                            "cannot iterate over a slice of `{}` by value: it borrows elements that own resources; iterate it by index",
                                            elem_ty.node
                                        ),
                                    );
                                }
                                // An element `&T!` of a shared array or a slice
                                // is shared (plan C20dg: `for x : a` with `a:
                                // &[&T!; 1]` wrote through `x`).
                                let shared_elements = resolved_iter_eval_ty
                                    .as_ref()
                                    .is_some_and(|ty| self.reference_chain_has_shared_level(ty))
                                    || self.place_reached_through_shared_reference(expr);
                                let shared_element = |ty: &TypeKind| match ty {
                                    TypeKind::MutRef { inner } if shared_elements && !self.is_str_pointee(&inner.node) => {
                                        TypeKind::Ref { inner: inner.clone() }
                                    }
                                    other => other.clone(),
                                };
                                match iter_ty {
                                    Some(TypeKind::Array { elem_ty, .. }) => shared_element(&elem_ty.node),
                                    Some(TypeKind::Slice { elem_ty }) => shared_element(&elem_ty.node),
                                    Some(_) if prelude_array.is_some() => {
                                        prelude_array.clone().expect("array element")
                                    }
                                    Some(_) if iterator_item.is_some() => {
                                        iterator_item.expect("iterator item")
                                    }
                                    Some(TypeKind::Error) => TypeKind::Error,
                                    Some(t) => {
                                        // An iterator protocol declared for
                                        // other type arguments (plan C20ge).
                                        let hint = match self.resolve_type_aliases(&t) {
                                            TypeKind::Named { name, type_args } if !type_args.is_empty() => self
                                                .resolve_symbol(&format!("{name}.has_next"))
                                                .and_then(|symbol| symbol.params.first().cloned())
                                                .map(|receiver| match receiver {
                                                    TypeKind::Ref { inner } | TypeKind::MutRef { inner } => inner.node,
                                                    other => other,
                                                })
                                                .map(|receiver| format!("; `has_next` and `next` are declared for `{receiver}`, which does not cover it")),
                                            _ => None,
                                        };
                                        self.push_error(
                                            expr.span,
                                            "S01",
                                            match hint {
                                                Some(hint) => format!("cannot iterate over type '{t}'{hint}"),
                                                None => format!("cannot iterate over type '{t}'; expected array or slice"),
                                            },
                                        );
                                        TypeKind::Error
                                    }
                                    None => TypeKind::Error,
                                }
                            }
                        };
                        // `for value : items` or `for index, value : items`.
                        let (value_position, index_position) =
                            if vars.len() >= 2 { (1, Some(0)) } else { (0, None) };
                        if let Some(name) = vars.get(value_position) {
                            self.declare(
                                name.clone(),
                                Symbol {
                                    kind: SymbolKind::Variable { mutable: true },
                                    ty: Some(loop_var_ty.clone()),
                                    span: var_spans
                                        .get(value_position)
                                        .copied()
                                        .unwrap_or(stmt.span),
                                    params: vec![],
                                    used: false,
                                    initialized: true,
                                    is_import: false,
                                    import_path: None,
                                    const_value: None,
                                    variadic: false,
                                    attributes: Vec::new(),
                                    public: false,
                                    unsafe_fn: false,
                                    generic_params: vec![],
                                },
                            );
                        }
                        if let Some(name) = index_position.and_then(|position| vars.get(position)) {
                            self.declare(
                                name.clone(),
                                Symbol {
                                    kind: SymbolKind::Variable { mutable: true },
                                    ty: Some(TypeKind::Usize),
                                    span: index_position
                                        .and_then(|position| var_spans.get(position))
                                        .copied()
                                        .unwrap_or(stmt.span),
                                    params: vec![],
                                    used: false,
                                    initialized: true,
                                    is_import: false,
                                    import_path: None,
                                    const_value: None,
                                    variadic: false,
                                    attributes: Vec::new(),
                                    public: false,
                                    unsafe_fn: false,
                                    generic_params: vec![],
                                },
                            );
                        }
                        self.type_check_loop_initialization(
                            body,
                            None,
                            None,
                            true,
                            expected_return,
                            checkpoint,
                        )?;
                        self.exit_scope_collect();
                        return Ok(false);
                    }
                }
            }
            StmtKind::Break => {
                self.record_initialization_loop_exit(true);
                if self.loop_depth == 0 {
                    self.push_error(stmt.span, "S11", "break outside of loop".to_string());
                }
                true
            }
            StmtKind::Continue => {
                self.record_initialization_loop_exit(false);
                if self.loop_depth == 0 {
                    self.push_error(stmt.span, "S11", "continue outside of loop".to_string());
                }
                true
            }
            StmtKind::UnsafeBlock { body } => {
                self.unsafe_depth += 1;
                self.unsafe_bodies.extend(self.current_function.last().cloned());
                let terminal = self.type_check_block(body, expected_return, checkpoint)?;
                self.unsafe_depth -= 1;
                terminal
            }
            StmtKind::ExprStmt(expr) => {
                // A call that never returns (`panic(...)`, any `!` function)
                // ends the path like `ret`. A `match` statement discards its
                // value: arms may yield references (`Some(_): a = &x`).
                let discarded = matches!(expr.node, ExprKind::Match { .. }).then_some((expr.span.start, expr.span.end));
                let previous = std::mem::replace(&mut self.discarded_match_span, discarded);
                let eval = self.type_check_expr(expr, true);
                self.discarded_match_span = previous;
                matches!(eval.ty, Some(TypeKind::Never))
            }
            StmtKind::CfgBlock { body, condition } => {
                if super::item_should_include(std::slice::from_ref(condition)) {
                    self.type_check_block(body, expected_return, checkpoint)?
                } else {
                    false
                }
            }
        })
    }

    fn type_check_expr_expected(
        &mut self,
        expr: &Expr,
        reachable: bool,
        expected: Option<&TypeKind>,
    ) -> ExprEval {
        // `Error` marks a parameter whose type still mentions an uninferred
        // binder: the argument is checked on its own and inference follows.
        let expected = expected.filter(|ty| !matches!(ty, TypeKind::Error));
        if let Some(eval) = self.type_check_contextual_none_value(expr, reachable, expected) {
            self.reject_nested_owned_function_expression(expr, &eval);
            return eval;
        }
        if let Some(eval) = self.type_check_contextual_sum_constructor(expr, reachable, expected) {
            self.reject_nested_owned_function_expression(expr, &eval);
            return eval;
        }
        if let ExprKind::Closure { params, body, .. } = &expr.node {
            let eval = self.type_check_closure_expr(expr, params, body, reachable, expected);
            self.reject_nested_owned_function_expression(expr, &eval);
            return eval;
        }
        if let Some(expected) = expected {
            self.contextual_expected_types.push(expected.clone());
            // A trait object converts the whole expression once, not each arm;
            // a value that holds one (`Some(K { .. })` for `Option[dyn Val]`,
            // plan C20lc) is built with it in every arm.
            let resolved = self.resolve_type_aliases(expected);
            if let ExprKind::Match { .. } = &expr.node
                && (matches!(resolved, TypeKind::Named { .. }) || !resolved.to_string().contains("dyn "))
            {
                self.match_expected_types.insert((expr.span.start, expr.span.end), expected.clone());
            }
        }
        let eval = self.type_check_expr(expr, reachable);
        if expected.is_some() {
            self.contextual_expected_types.pop();
        }
        eval
    }

    fn reject_nested_owned_function_expression(&mut self, expr: &Expr, eval: &ExprEval) {
        let constructs_qualified_sum = match &expr.node {
            ExprKind::MethodCall {
                object,
                method,
                args,
                named_args,
                ..
            } if matches!(&object.node, ExprKind::Ident(name) if name == "Option" || name == "Result")
                && matches!(method.as_str(), "Some" | "Ok" | "Err") =>
            {
                args.iter()
                    .chain(named_args.iter().map(|(_, argument)| argument))
                    .any(|argument| self.expression_has_owned_function_type(argument))
            }
            _ => false,
        };
        if constructs_qualified_sum
            || eval.ty.as_ref().is_some_and(|ty| {
                self.unsupported_function_value(&self.resolve_type_aliases(ty))
            })
        {
            self.push_error(
                expr.span,
                "S10",
                "expressions cannot construct aggregates containing owned function values: a closure environment cannot live in a C function pointer type or a C flexible array member"
                    .to_string(),
            );
        }
    }

    fn expression_has_owned_function_type(&self, expr: &Expr) -> bool {
        self.latest_annotation(expr.span)
            .and_then(|annotation| annotation.ty.as_ref())
            .is_some_and(|ty| matches!(self.resolve_type_aliases(ty), TypeKind::Fn { .. }))
            || match &expr.node {
                ExprKind::Ident(name) => self.resolve_symbol(name).is_some_and(|symbol| {
                    symbol.ty.as_ref().is_some_and(|ty| {
                        matches!(self.resolve_type_aliases(ty), TypeKind::Fn { .. })
                    })
                }),
                ExprKind::Group(inner) | ExprKind::Cast { expr: inner, .. } => {
                    self.expression_has_owned_function_type(inner)
                }
                _ => false,
            }
    }

    fn type_check_contextual_none_value(
        &mut self,
        expr: &Expr,
        reachable: bool,
        expected: Option<&TypeKind>,
    ) -> Option<ExprEval> {
        let (ExprKind::Ident(name), Some(expected)) = (&expr.node, expected) else {
            return None;
        };
        let resolved = self.resolve_bare_fn_name(name)?;
        let symbol = self.resolve_symbol(&resolved)?;
        if builtin_constructor_kind(&resolved, &symbol) != Some("None") {
            return None;
        }
        let expected = self.resolve_type_aliases(expected);
        if !matches!(
            &expected,
            TypeKind::Named { name, type_args }
                if name.rsplit('.').next() == Some("Option") && type_args.len() == 1
        ) {
            return None;
        }
        let _ = self.resolve_for_read(name);
        let eval = ExprEval {
            ty: Some(expected),
            const_value: None,
        };
        self.annotate_expr(expr, &eval, reachable, Some(resolved));
        Some(eval)
    }

    fn type_check_contextual_sum_constructor(
        &mut self,
        expr: &Expr,
        reachable: bool,
        expected: Option<&TypeKind>,
    ) -> Option<ExprEval> {
        let Some(expected) = expected else {
            return None;
        };
        let ExprKind::Call {
            callee,
            type_args,
            args,
            named_args,
        } = &expr.node
        else {
            return None;
        };
        let ExprKind::Ident(callee_name) = &callee.node else {
            return None;
        };
        let resolved = self.resolve_bare_fn_name(callee_name)?;
        let symbol = self.resolve_symbol(&resolved)?;
        let constructor = builtin_constructor_kind(&resolved, &symbol)?;

        let expected = self.resolve_type_aliases(expected);
        let (expected_name, expected_args) = match &expected {
            TypeKind::Named { name, type_args } => {
                (name.rsplit('.').next().unwrap_or(name), type_args)
            }
            _ => return None,
        };

        let payload_index = match (constructor, expected_name) {
            ("None", "Option") if expected_args.len() == 1 => None,
            ("Some", "Option") if expected_args.len() == 1 => Some(0),
            ("Ok", "Result") if expected_args.len() == 2 => Some(0),
            ("Err", "Result") if expected_args.len() == 2 => Some(1),
            _ => return None,
        };

        let expected_arg_count = usize::from(payload_index.is_some());
        if !type_args.is_empty() {
            self.push_error(
                expr.span,
                "S14",
                format!("{constructor} gets its type arguments from the surrounding type"),
            );
        }
        if !named_args.is_empty() {
            self.push_error(
                expr.span,
                "S08",
                format!("{constructor} does not accept named arguments"),
            );
        }
        if args.len() != expected_arg_count {
            self.push_error(
                expr.span,
                "S08",
                format!("{constructor} expects exactly {expected_arg_count} argument(s)"),
            );
        }

        let mut inferred_payload = None;
        if let Some(index) = payload_index {
            let parameter = &expected_args[index].node;
            // Open as a whole (`Some(x)` for `Option[T]`) or in part
            // (`Some(x)` for `Option[Option[T]]`): the payload tells the rest.
            let unknown = matches!(parameter, TypeKind::Error);
            let open = type_contains_error(parameter);
            if let Some(payload) = args.first() {
                let eval = if unknown {
                    self.type_check_part(payload, reachable, None)
                } else {
                    self.type_check_expr_expected(payload, reachable, Some(parameter))
                };
                if let Some(actual) = eval.ty {
                    if unknown || (open && self.check_expr_compat(payload, parameter, &actual)) {
                        inferred_payload = Some((index, actual));
                    } else if !self.check_expr_compat(payload, parameter, &actual) {
                        self.push_error(
                            payload.span,
                            "S08",
                            format!("{constructor} payload: expected {parameter}, got {actual}"),
                        );
                    }
                }
            }
            let layout_type = inferred_payload.as_ref().map_or(parameter, |(_, actual)| actual);
            let resolved = self.resolve_type_aliases(layout_type);
            if !matches!(resolved, TypeKind::Error)
                && crate::runtime_layout::runtime_value_layout(&resolved).slot_count().is_none()
            {
                self.push_error(
                    expr.span,
                    "S14",
                    format!(
                        "{constructor} payload `{resolved}` cannot be stored through the current one-slot enum representation"
                    ),
                );
            }
        }
        for arg in args.iter().skip(expected_arg_count) {
            self.type_check_expr(arg, reachable);
        }
        let mut expected = expected;
        if let Some((index, inferred)) = inferred_payload
            && let TypeKind::Named { type_args, .. } = &mut expected
        {
            type_args[index].node = inferred;
        }

        let _ = self.resolve_for_read(callee_name);
        *self.call_counts.entry(constructor.to_string()).or_insert(0) += 1;
        let eval = ExprEval {
            ty: Some(expected),
            const_value: None,
        };
        self.annotate_expr(expr, &eval, reachable, Some(resolved));
        Some(eval)
    }

    /// Two values of one choice or list tell each other's open types (`None`
    /// beside `Some(1)`, `Ok(1)` beside `Err("x")`). Returns the type of
    /// `value`. What two values said while a type was open is compared again
    /// once it is complete (`complete_open_values`).
    fn join_open_types(&self, current: &mut TypeKind, mut value: TypeKind) -> TypeKind {
        if type_contains_error(current) {
            *current = self.resolve_type_aliases(current);
            fill_open_type(current, &self.resolve_type_aliases(&value));
        }
        if type_contains_error(&value) {
            value = self.resolve_type_aliases(&value);
            fill_open_type(&mut value, &self.resolve_type_aliases(current));
        }
        value
    }

    /// The arms or elements `values`, of the types they had, all have the
    /// type `joined` now. A comparison made while a type was open passed, or
    /// was not deferred to the specializations of a generic body, so each is
    /// repeated with the complete types.
    fn complete_open_values(&mut self, values: &[(&Expr, TypeKind)], joined: &TypeKind, what: &str) {
        if !values.iter().any(|(_, ty)| type_contains_error(ty)) {
            return;
        }
        let resolved = self.resolve_type_aliases(joined);
        for (value, ty) in values {
            self.complete_sum_argument(value, ty, joined);
            let mut completed = self.resolve_type_aliases(ty);
            fill_open_type(&mut completed, &resolved);
            if !self.compatible_in_template(value, joined, &completed)
                && !self.errors.iter().any(|error| {
                    error.code == "S01" && error.span.start <= value.span.start && value.span.end <= error.span.end
                })
            {
                self.push_error(value.span, "S01", format!("{what} type mismatch: expected {joined}, got {completed}"));
            }
        }
    }

    /// Fill the unused variant's type once the other arguments have fixed
    /// the callee's generic signature. The payload was already checked.
    fn complete_sum_argument(&mut self, argument: &Expr, actual: &TypeKind, parameter: &TypeKind) {
        let TypeKind::Named { name, type_args } = actual else {
            return;
        };
        if !matches!(
            (name.rsplit('.').next(), type_args.len()),
            (Some("Option"), 1) | (Some("Result"), 2)
        ) || !type_args.iter().any(|arg| type_contains_error(&arg.node))
        {
            return;
        }
        let parameter = self.resolve_type_aliases(parameter);
        let TypeKind::Named { name: expected_name, type_args: expected_args } = &parameter else {
            return;
        };
        if name != expected_name || type_args.len() != expected_args.len() {
            return;
        }
        // The open type of any other call belongs to its own type arguments
        // (`opt(None)` of `fn opt[T](x: T) Option[T]`).
        if !is_sum_constructor_or_value(argument) {
            return;
        }
        let mut completed = actual.clone();
        fill_open_type(&mut completed, &parameter);
        // So are the arms of a choice (`if c { None } else { None }`).
        if let ExprKind::Match { arms, .. } = &strip_expr_groups(argument).node {
            for arm in arms {
                if let Some(ty) = self.latest_annotation(arm.expr.span).and_then(|annotation| annotation.ty.clone()) {
                    self.complete_sum_argument(&arm.expr, &ty, &parameter);
                    // What an arm already said must be what the others fixed.
                    if !type_contains_error(&ty) && !self.compatible_in_template(&arm.expr, &parameter, &ty) {
                        self.push_error(
                            arm.expr.span,
                            "S01",
                            format!("match arm type mismatch: expected {parameter}, got {ty}"),
                        );
                    }
                }
            }
        }
        // So is the payload's own (`Some(None)`).
        if let ExprKind::Call { callee, args, .. } = &strip_expr_groups(argument).node
            && let ExprKind::Ident(constructor) = &callee.node
            && let Some(payload) = args.first()
        {
            let index = usize::from(constructor.rsplit('.').next() == Some("Err"));
            if let (Some(actual), Some(expected)) = (type_args.get(index), expected_args.get(index)) {
                self.complete_sum_argument(payload, &actual.node, &expected.node);
            }
        }
        // A hidden `qo` argument completes the argument as written too
        // (`qo pick(None, k())`): that is the value code generation binds.
        let written = match &argument.node {
            ExprKind::Ident(name) if crate::parser::ast::is_qo_argument_name(name) => {
                self.qo_argument_spans.get(name).copied()
            }
            _ => None,
        };
        let mut spans: Vec<Span> = std::iter::once(argument.span).chain(written).collect();
        let mut value = argument;
        while let ExprKind::Group(inner) = &value.node {
            spans.push(inner.span);
            value = inner;
        }
        for span in spans {
            if let Some(position) = self.latest_annotation_position(span) {
                self.annotated_exprs[position].ty = Some(completed.clone());
            }
        }
        // The hidden binding takes the completed type too: what captures
        // it (the spawned closure) owns, and destroys, an `Option[i64]`.
        if written.is_some()
            && let ExprKind::Ident(name) = &argument.node
        {
            for annotation in self.annotated_exprs.iter_mut().rev() {
                if annotation.resolved_binding.as_ref().is_some_and(|binding| {
                    &binding.name == name && matches!(binding.kind, SymbolKind::Variable { .. })
                }) && annotation.ty.as_ref().is_some_and(type_contains_error)
                {
                    annotation.ty = Some(completed.clone());
                }
            }
            for scope in self.scopes.iter_mut().rev() {
                if let Some(symbol) = scope.get_mut(name) {
                    symbol.ty = Some(completed);
                    break;
                }
            }
        }
    }

    fn type_check_closure_expr(
        &mut self,
        expr: &Expr,
        params: &[String],
        body: &Expr,
        reachable: bool,
        expected: Option<&TypeKind>,
    ) -> ExprEval {
        let eval = self.type_check_closure_expr_inner(expr, params, body, reachable, expected);
        // A call through a `fn` value of this shape may run this body
        // (`closed_function_value_targets`); an untyped literal counts for
        // every shape.
        self.closure_values.push(super::ownership::ClosureValue {
            ty: eval.ty.clone().unwrap_or(TypeKind::Error),
            creator: self.current_function.last().cloned(),
            span: (expr.span.start, expr.span.end),
            params: params.to_vec(),
        });
        eval
    }

    fn type_check_closure_expr_inner(
        &mut self,
        expr: &Expr,
        params: &[String],
        body: &Expr,
        reachable: bool,
        expected: Option<&TypeKind>,
    ) -> ExprEval {
        let once = matches!(expr.node, ExprKind::Closure { once: true, .. });
        let mut captured_types: Vec<(String, TypeKind)> = Vec::new();
        let mut captured_names = Vec::new();
        collect_expr_identifiers(body, &mut captured_names);
        captured_names.sort();
        captured_names.dedup();
        // What the body changes as written, and what template text in it
        // changes (D-044 lowers neither of the latter).
        let direct_changes = crate::parser::captures::capture_changes(body, params);
        let placeholder_changes: Vec<_> = crate::parser::captures::placeholder_arguments(body, params)
            .iter()
            .flat_map(|(argument, bound)| crate::parser::captures::capture_changes(argument, bound))
            .collect();
        let mut capture_checks: Vec<CaptureCheck> = Vec::new();
        for name in captured_names {
            if params.contains(&name) {
                continue;
            }
            if let Some(symbol) = self.resolve_symbol(&name)
                && matches!(
                    symbol.kind,
                    SymbolKind::Variable { .. } | SymbolKind::Parameter
                )
                && let Some(ty) = symbol.ty.as_ref()
            {
                let resolved = self.resolve_type_aliases(ty);
                captured_types.push((name.clone(), resolved.clone()));
                // Owned single-slot values (structs, enums, String, Array)
                // move into the closure environment (D-023 В14Г). A `qo`
                // closure may consume them; others borrow them.
                let _ = once;
                // Fixed arrays, `fn` values and trait objects are owners too
                // (D-038 item 8); a trait object is then rejected by the
                // `Transfer` capture rule (D-036).
                let moved_owner = matches!(
                    resolved,
                    TypeKind::Named { .. } | TypeKind::Array { .. } | TypeKind::Fn { .. } | TypeKind::Dyn { .. }
                );
                // References (`&T`, `&T!`), `str` views and slices are copied
                // into the environment; the closure then holds their borrows
                // (D-038 items 1 and 8), tracked by the borrow checker.
                let borrowed_capture = matches!(
                    resolved,
                    TypeKind::Ref { .. } | TypeKind::MutRef { .. } | TypeKind::Str | TypeKind::Slice { .. }
                );
                // A rejected `qo` argument binds an error value; one that
                // never returns (`qo f(panic("x"), k())`) leaves the spawn
                // unreachable.
                let rejected_qo_argument = crate::parser::ast::is_qo_argument_name(&name)
                    && matches!(resolved, TypeKind::Error | TypeKind::Never);
                // A `void` value holds nothing (`qo f(noop(), k())` binds
                // one; plan C20ea).
                let void_capture = matches!(resolved, TypeKind::Void);
                if !closure_capture_is_plain_copy(&resolved)
                    && !moved_owner
                    && !borrowed_capture
                    && !rejected_qo_argument
                    && !void_capture
                {
                    self.push_error(
                        expr.span,
                        "S10",
                        format!(
                            "closure cannot capture `{name}` of type `{resolved}`: a closure captures numbers, `bool`, references, views, slices, raw pointers and owned values"
                        ),
                    );
                }
                // A method call mutates a capture only through an exclusive
                // `&T!` receiver; consuming calls are moves (borrow pass).
                // The receiver's own type decides (`o.w.bump()` calls
                // `W.bump`), followed from the capture through fields and
                // elements; an unknown path falls back to the capture's type.
                // A receiver reached through a reference (`l.target.bump()`
                // with `target: &W!`) changes the referent, not the capture.
                let exclusive = |object: &Expr, method: &str| {
                    let receiver = match self.capture_place_type(&name, &resolved, object) {
                        // A reference stored in the capture (`o.r.bump()`).
                        CapturePlace::Owned(TypeKind::Ref { .. } | TypeKind::MutRef { .. })
                            if !matches!(&ungrouped_expr(object).node, ExprKind::Ident(_)) =>
                        {
                            return false;
                        }
                        CapturePlace::Owned(ty) => ty,
                        CapturePlace::ThroughReference => return false,
                        CapturePlace::Unknown => resolved.clone(),
                    };
                    let receiver = match receiver {
                        TypeKind::Ref { inner } | TypeKind::MutRef { inner } => self.resolve_type_aliases(&inner.node),
                        other => other,
                    };
                    // A bounded type parameter's method has the receiver its
                    // trait declares (plan C20em).
                    self.explicit_method_receiver_capabilities(&receiver, method).1
                };
                let reference_capture = matches!(resolved, TypeKind::Ref { .. } | TypeKind::MutRef { .. });
                let through_reference = matches!(resolved, TypeKind::MutRef { .. });
                // A `const` gets its own assignment errors; a `var` or a
                // parameter changed in template text would change the
                // closure's copy. D-044 lowers neither template text nor a
                // closure written in it.
                let changeable = matches!(
                    symbol.kind,
                    SymbolKind::Variable { mutable: true } | SymbolKind::Parameter
                );
                // Whether a change reaches the captured value itself: a
                // place reached through a reference stored in it, or a
                // method through a captured reference, changes the referent;
                // a captured reference itself changes only when rebound.
                // `&p!` is decided after the body is checked: lent on as a
                // shared reference (`peek(&w!)` with `w: &W`) or
                // auto-dereferenced (`bumpw(&r!)` for `r: &W!`, `byint(&n!)`)
                // it changes nothing; kept exclusive (`rebind(&r!, to)`,
                // `bump(&n!)`) it can change the copy.
                let changes_capture = |changes: &[(String, crate::parser::captures::CaptureChange)]| {
                    let mut found = CaptureChanges::default();
                    for (root, change) in changes {
                        if root != &name {
                            continue;
                        }
                        use crate::parser::captures::CaptureChange;
                        let place_kind = |place: &Expr| {
                            if reference_capture {
                                if matches!(&bare_place(place).node, ExprKind::Ident(ident) if ident == &name) {
                                    CapturePlace::Owned(resolved.clone())
                                } else {
                                    CapturePlace::ThroughReference
                                }
                            } else {
                                self.capture_place_type(&name, &resolved, place)
                            }
                        };
                        match change {
                            CaptureChange::Place(place) => {
                                found.definite |= !matches!(place_kind(place), CapturePlace::ThroughReference);
                            }
                            // `match &n! { p: .. }` binds copies of what it
                            // reaches, never the capture itself.
                            CaptureChange::Borrow { copied: true, .. } => {}
                            // `&p!` of a part of the capture: decided once the
                            // body is checked (lent on as a shared reference
                            // or auto-dereferenced to a value it changes
                            // nothing).
                            CaptureChange::Borrow { place, span, .. } => match place_kind(place) {
                                CapturePlace::ThroughReference => {}
                                CapturePlace::Owned(_) => found.reborrows.push(*span),
                                CapturePlace::Unknown => found.definite = true,
                            },
                            CaptureChange::Method { receiver, method } => {
                                found.definite |= !reference_capture && exclusive(receiver, method);
                            }
                        }
                    }
                    found
                };
                let direct = changes_capture(&direct_changes);
                let mut check = CaptureCheck {
                    name: name.clone(),
                    mutable_var: matches!(symbol.kind, SymbolKind::Variable { mutable: true }),
                    is_parameter: matches!(symbol.kind, SymbolKind::Parameter),
                    // D-044 lowers only a `var`: `&n!` of a captured
                    // parameter borrowed the closure's copy (`|| bump(&n!)`
                    // left `n` as it was). So did one of a variable it did
                    // not lower (a loop's own one in its header, plan C20ep).
                    direct: if changeable { direct.clone() } else { CaptureChanges::default() },
                    in_placeholder: if changeable { changes_capture(&placeholder_changes) } else { CaptureChanges::default() },
                    unlowered: if changeable && self.format_placeholder_depth > 0 { direct } else { CaptureChanges::default() },
                    body: false,
                };
                check.body = expr_mutates_ident_with(body, &name, &exclusive, through_reference);
                capture_checks.push(check);
            }
        }
        let expected = expected.map(|ty| self.resolve_type_aliases(ty));
        let expected_signature = match expected.as_ref() {
            Some(TypeKind::Fn { params, return_ty }) => {
                Some((params.clone(), return_ty.node.clone()))
            }
            Some(other) => {
                self.push_error(
                    expr.span,
                    "S14",
                    format!("closure requires a Quazi `fn` type, got {other}"),
                );
                None
            }
            None => None,
        };

        if !params.is_empty() && expected_signature.is_none() {
            self.push_error(
                expr.span,
                "S14",
                "closure parameter types cannot be inferred here; assign the closure to an explicit `fn(...) Return` type"
                    .to_string(),
            );
        }

        let (parameter_types, expected_return) = expected_signature.unwrap_or_else(|| {
            (
                params
                    .iter()
                    .map(|_| Spanned::new(TypeKind::Error, expr.span))
                    .collect(),
                TypeKind::Error,
            )
        });
        for parameter in &parameter_types {
            let resolved = self.resolve_type_aliases(&parameter.node);
            if !closure_capture_is_plain_copy(&resolved)
                && !closure_borrowed_value(&resolved)
                && !closure_owned_value(&resolved)
            {
                self.push_error(
                    parameter.span,
                    "S10",
                    format!(
                        "closure parameters of type `{resolved}` are not supported (a closure parameter is a number, `bool`, reference, view, slice, raw pointer or an owned value)"
                    ),
                );
            }
        }
        // An owned result moves to the caller (plan item 48); a `qo`
        // closure's moves through its qoroutine's result slot and `join`.
        let owned_once_result = |ty: &TypeKind| closure_owned_value(ty) || once && matches!(ty, TypeKind::Named { .. });
        if !matches!(
            expected_return,
            TypeKind::Error | TypeKind::Void | TypeKind::Never
        ) && !closure_capture_is_plain_copy(&self.resolve_type_aliases(&expected_return))
            && !closure_borrowed_value(&self.resolve_type_aliases(&expected_return))
            && !owned_once_result(&self.resolve_type_aliases(&expected_return))
        {
            self.push_error(
                expr.span,
                "S10",
                format!(
                    "closure return type `{expected_return}` is not supported (a closure returns a number, `bool`, reference, view, slice, raw pointer or an owned value)"
                ),
            );
        }
        if parameter_types.len() != params.len() {
            self.push_error(
                expr.span,
                "S08",
                format!(
                    "closure expects {} parameter(s), but its target type declares {}",
                    params.len(),
                    parameter_types.len()
                ),
            );
        }

        let outer_initialization = self.initialization_snapshot();
        self.enter_scope();
        for (index, name) in params.iter().enumerate() {
            let ty = parameter_types
                .get(index)
                .map(|ty| ty.node.clone())
                .unwrap_or(TypeKind::Error);
            self.declare(
                name.clone(),
                Symbol {
                    kind: SymbolKind::Parameter,
                    ty: Some(ty),
                    span: expr.span,
                    params: Vec::new(),
                    used: false,
                    initialized: true,
                    is_import: false,
                    import_path: None,
                    const_value: None,
                    variadic: false,
                    attributes: Vec::new(),
                    public: false,
                    unsafe_fn: false,
                    generic_params: Vec::new(),
                },
            );
        }
        let previous_return = self.current_return_type.replace(expected_return.clone());
        // Shared coercions are looked up by offset: only this body's count.
        let outer_shared_arguments = std::mem::take(&mut self.shared_reference_arguments);
        let body_eval = self.type_check_argument(body, reachable, Some(&expected_return), None, None);
        if once {
            self.reject_borrowed_qo_arguments(body);
        }
        self.report_capture_changes(expr.span, capture_checks);
        self.shared_reference_arguments.extend(outer_shared_arguments);
        self.current_return_type = previous_return;
        self.exit_scope_collect();
        self.restore_initialization(&outer_initialization);
        self.initialization_condition = None;

        // A `dyn Trait` result converts a concrete body (`|n| Tok { id: n }`
        // for `fn(i32) dyn Get`), like a function's `ret`; so does a fixed
        // array of trait objects (`|| [K { a: 3 }]` for `fn() [dyn Val; 1]`).
        let converts_to_dyn = (matches!(self.resolve_type_aliases(&expected_return), TypeKind::Dyn { .. })
            || self.array_holds_dyn(&expected_return))
            && body_eval
                .ty
                .clone()
                .is_some_and(|actual| self.check_expr_compat(body, &expected_return, &actual));
        // An assignment body (`|v| p.n = v`) is a statement: it gives a
        // `void` closure no value.
        // So is a call whose result is a plain `Copy` value, which owns
        // nothing to destroy (`|| (|| n += 1)()`, plan C20af).
        let assignment_body = matches!(self.resolve_type_aliases(&expected_return), TypeKind::Void)
            && (matches!(
                body.node,
                ExprKind::Assign { .. } | ExprKind::CompoundAssign { .. } | ExprKind::IncDec { .. }
            ) || (matches!(body.node, ExprKind::Call { .. } | ExprKind::MethodCall { .. })
                && body_eval.ty.as_ref().is_some_and(|actual| self.is_plain_copy_type(actual))));
        // A body of literals takes the declared numeric result type
        // (`const f: fn() usize = || 0;`, `[1, 2]` for `[f64; 2]`), like
        // `ret 0` in a function, and so does a choice of them.
        let literal_body = body_eval.ty.clone().is_some_and(|actual| {
            (is_number_literals(body) || self.is_untyped_integer(body))
                && self.check_expr_compat(body, &expected_return, &actual)
        });
        if let Some(actual) = &body_eval.ty
            && !matches!(expected_return, TypeKind::Error)
            && !converts_to_dyn
            && !assignment_body
            && !literal_body
            && !self.result_lends_as(&expected_return, actual)
        {
            self.push_error(
                body.span,
                "S01",
                format!(
                    "closure return type mismatch: expected {}, got {}",
                    expected_return, actual
                ),
            );
        }

        let return_ty = if matches!(expected_return, TypeKind::Error) {
            body_eval.ty.unwrap_or(TypeKind::Void)
        } else {
            expected_return
        };
        let resolved_return = self.resolve_type_aliases(&return_ty);
        if !matches!(
            resolved_return,
            TypeKind::Void | TypeKind::Never | TypeKind::Error
        ) && !closure_capture_is_plain_copy(&resolved_return)
            && !closure_borrowed_value(&resolved_return)
            && !owned_once_result(&resolved_return)
        {
            self.push_error(
                body.span,
                "S10",
                format!(
                    "closure return type `{return_ty}` is not supported (a closure returns a number, `bool`, reference, view, slice, raw pointer or an owned value)"
                ),
            );
        }
        self.reject_lending_closure(expr.span, &captured_types, &parameter_types, &resolved_return);
        let eval = ExprEval {
            ty: Some(TypeKind::Fn {
                params: parameter_types,
                return_ty: Box::new(Spanned::new(return_ty, expr.span)),
            }),
            const_value: None,
        };
        self.annotate_expr(expr, &eval, reachable, None);
        eval
    }

    /// A closure holding an exclusive capability (a captured `&T!`, also
    /// inside a captured aggregate) changes its referent on every call, so
    /// nothing borrowed may leave a call: its result cannot hold borrows,
    /// and no parameter or capture may be a place that can store one (a
    /// view kept from one call would dangle after the next call grows or
    /// replaces the referent). The same rule makes Rust's `FnMut` closures
    /// unable to lend from their state (D-038 item 8).
    fn reject_lending_closure(
        &mut self,
        span: Span,
        captures: &[(String, TypeKind)],
        params: &[Spanned<TypeKind>],
        result: &TypeKind,
    ) {
        let Some(exclusive) = captures
            .iter()
            .find(|(_, ty)| self.bc_may_hold_exclusive_reference(ty, &mut HashSet::new()))
            .map(|(name, _)| name.clone())
        else {
            return;
        };
        let reason = if !matches!(result, TypeKind::Void | TypeKind::Never | TypeKind::Error)
            && self.bc_may_hold_borrowed_views(result)
        {
            Some(format!("return a borrowed value (`{result}`)"))
        } else if let Some(param) = params.iter().find(|param| self.can_store_borrows(&param.node, &mut HashSet::new())) {
            Some(format!("take a parameter that can store borrowed values (`{}`)", param.node))
        } else {
            captures
                .iter()
                .find(|(_, ty)| self.can_store_borrows(ty, &mut HashSet::new()))
                .map(|(name, ty)| format!("capture `{name}`, which can store borrowed values (`{ty}`)"))
        };
        if let Some(reason) = reason {
            self.push_error(
                span,
                "S10",
                format!(
                    "a closure capturing the exclusive reference `{exclusive}` cannot {reason}: a later call may change what it points to; return or store owned values"
                ),
            );
        }
    }

    /// Whether writing through a value of `ty` can store a borrowed value
    /// somewhere that outlives the write (`&Array[&T]!`, `&Option[str]!`, a
    /// struct holding such a reference).
    fn can_store_borrows(&self, ty: &TypeKind, visiting: &mut HashSet<String>) -> bool {
        match self.resolve_type_aliases(ty) {
            TypeKind::MutRef { inner } => {
                self.bc_may_hold_borrowed_views(&inner.node) || self.can_store_borrows(&inner.node, visiting)
            }
            TypeKind::Dyn { .. } => true,
            TypeKind::Ref { inner } => self.can_store_borrows(&inner.node, visiting),
            TypeKind::Array { elem_ty, .. } | TypeKind::Slice { elem_ty } => self.can_store_borrows(&elem_ty.node, visiting),
            TypeKind::Named { name, type_args } => {
                if type_args.iter().any(|argument| self.can_store_borrows(&argument.node, visiting)) {
                    return true;
                }
                if !visiting.insert(name.clone()) {
                    return false;
                }
                let fields: Vec<TypeKind> = self
                    .struct_defs
                    .get(&name)
                    .map(|fields| fields.iter().map(|(_, ty)| ty.clone()).collect())
                    .or_else(|| self.enums.get(&name).map(|info| info.variant_fields.values().flatten().cloned().collect()))
                    .unwrap_or_default();
                fields.iter().any(|field| self.can_store_borrows(field, visiting))
            }
            _ => false,
        }
    }

    /// The type of `[]`, a fixed array without elements: only the place that
    /// it is written for tells what they would be. Without a type it passed
    /// for a value of any type.
    fn empty_array_type(&mut self, span: Span) -> TypeKind {
        // `void` stands for a place that tells nothing.
        let expected = self
            .contextual_expected_types
            .last()
            .map(|expected| self.resolve_type_aliases(expected))
            .filter(|expected| !matches!(expected, TypeKind::Void));
        match expected {
            Some(TypeKind::Array { elem_ty, .. }) => return TypeKind::Array { elem_ty, len: 0 },
            Some(TypeKind::Error) => {}
            Some(expected) => {
                let hint = match &expected {
                    TypeKind::Named { name, .. } if name == "Array" => "; write `Array.new()`",
                    _ => "",
                };
                self.push_error(span, "S01", format!("type mismatch: expected {expected}, got `[]`, a fixed array without elements{hint}"));
            }
            None => self.push_error(
                span,
                "S14",
                "cannot tell the element type of `[]`; declare it (`const a: [i64; 0] = []`), or write `Array.new()` for a list that grows".to_string(),
            ),
        }
        TypeKind::Error
    }

    pub(super) fn type_check_expr(&mut self, expr: &Expr, reachable: bool) -> ExprEval {
        let result = self.type_check_expr_inner(expr, reachable);
        if result.ty.is_none() {
            self.untyped_exprs.push(expr.span);
        }
        self.record_function_value_facts(expr, &result);
        // `p.field` / `p[i]` on a raw pointer were never lowered through the
        // pointer (a read returned garbage, a write crashed): require `*`.
        if let ExprKind::Field { object, .. } | ExprKind::Index { object, .. } = &expr.node
            && self
                .assignment_operand_type(object)
                .is_some_and(|ty| matches!(self.resolve_type_aliases(&ty), TypeKind::RawPtr { .. }))
        {
            self.push_error(
                expr.span,
                "S11",
                "a raw pointer has no fields or elements; dereference it first: `(*p).field`, `(*p)[i]`"
                    .to_string(),
            );
        }
        if matches!(expr.node, ExprKind::Call { .. } | ExprKind::MethodCall { .. }) {
            self.finish_borrowed_dyn_arguments(expr, &result);
        }
        if matches!(expr.node, ExprKind::Match { .. })
            && let Some((span, owner)) = self.hooked_part_arm(expr, &[])
            // An outer `match` sees the arms of an inner one again.
            && !self.errors.iter().any(|error| error.code == "S10" && error.span == span)
        {
            self.push_error(
                span,
                "S10",
                format!(
                    "cannot move this part out of `{owner}`, which has a `free` hook: the hook destroys the whole value; borrow the part, clone it, or bind the whole value"
                ),
            );
        }
        result
    }

    /// Whether `*r` at `span` is the object of a field, element or method
    /// access (`(*r).field`), which reaches into the referent and copies
    /// nothing (plan C20iq). The access is analyzed again as one through `r`.
    /// A placeholder's expression has no such second analysis.
    fn names_referent_place(&mut self, span: Span, referent: &TypeKind) -> bool {
        if !self.accessed_referents.contains(&(span.start, span.end))
            || self.format_placeholder_depth > 0
            || matches!(referent, TypeKind::Ref { .. } | TypeKind::MutRef { .. } | TypeKind::RawPtr { .. })
        {
            return false;
        }
        self.referent_places.push(span);
        true
    }

    fn type_check_expr_inner(&mut self, expr: &Expr, reachable: bool) -> ExprEval {
        self.initialization_condition = None;
        let mut initialization_condition = None;
        let mut resolved_method: Option<String> = None;
        // Generic arguments inferred for a module-qualified call (`mod.f(x)`).
        let mut inferred_type_args: Option<Vec<TypeKind>> = None;
        let mut shared_exclusive_read = false;
        if let ExprKind::Field { object, .. } | ExprKind::Index { object, .. } | ExprKind::MethodCall { object, .. } =
            &expr.node
        {
            let object = strip_expr_groups(object);
            if matches!(object.node, ExprKind::Unary { op: UnaryOpKind::Deref, .. }) {
                self.accessed_referents.insert((object.span.start, object.span.end));
            }
        }
        let result = match &expr.node {
            ExprKind::Literal(Literal::String(text))
                if !self
                    .format_template_literals
                    .contains(&(expr.span.start, expr.span.end)) =>
            {
                self.type_check_string_literal(expr, text, reachable)
            }
            ExprKind::Literal(lit) => {
                if matches!(lit, Literal::String(_)) {
                    self.type_check_template_placeholders(expr, reachable);
                }
                let ty = match lit {
                    // A literal above `i32::MAX` is an `i64`, above
                    // `i64::MAX` a `u64`: an `i32` cannot hold it (plan C20ke).
                    Literal::Int(value) => {
                        Self::literal_integer_type(i128::from(*value)).unwrap_or(TypeKind::Int32)
                    }
                    Literal::Float(_) => TypeKind::Float64,
                    Literal::String(_) => TypeKind::Ref {
                        inner: Box::new(Spanned::new(TypeKind::Str, expr.span)),
                    },
                    Literal::Bytes(_) => TypeKind::Bytes,
                    Literal::Bool(_) => TypeKind::Bool,
                };

                ExprEval {
                    ty: Some(ty),
                    const_value: Self::const_from_literal(lit),
                }
            }
            ExprKind::Ident(name) => {
                if let Some(resolved) = self.resolve_module_const_name(name) {
                    if resolved != *name {
                        let _ = self.resolve_for_read(name);
                    }
                    let sym = self.resolve_for_read(&resolved).expect("resolved const exists");
                    let eval = ExprEval {
                        ty: sym.ty,
                        const_value: sym.const_value,
                    };
                    self.annotate_expr(expr, &eval, reachable, None);
                    return eval;
                }
                if let Some(resolved) = self.resolve_bare_foreign_global_name(name) {
                    if resolved != *name {
                        let _ = self.resolve_for_read(name);
                    }
                    let sym = self
                        .resolve_for_read(&resolved)
                        .expect("resolved foreign global should exist");
                    if self.unsafe_depth == 0 {
                        self.push_error(
                            expr.span,
                            "S11",
                            format!("reading foreign global `{name}` requires unsafe context"),
                        );
                    }
                    let eval = ExprEval {
                        ty: sym.ty,
                        const_value: None,
                    };
                    self.annotate_foreign_global_expr(expr, &eval, reachable, resolved);
                    self.reject_nested_owned_function_expression(expr, &eval);
                    return eval;
                }
                // A zero-payload enum constructor may be used as a value (`None`) as
                // well as called (`None()`). Keep this narrow: locals still shadow the
                // builtin, and payload-bearing constructors remain function values.
                if name == "None"
                    && self.resolve_bare_fn_name(name).as_deref() == Some("None")
                    && self
                        .enums
                        .get("Option")
                        .and_then(|info| info.variants.get(name))
                        .is_some_and(|arity| *arity == 0)
                {
                    let _ = self.resolve_for_read(name);
                    let eval = ExprEval {
                        ty: Some(TypeKind::Named {
                            name: "Option".to_string(),
                            type_args: vec![Spanned::new(TypeKind::Error, expr.span)],
                        }),
                        const_value: None,
                    };
                    self.annotate_expr(expr, &eval, reachable, Some(name.clone()));
                    self.reject_nested_owned_function_expression(expr, &eval);
                    return eval;
                }
                // Prefer the module-qualified resolution when in a namespaced module.
                if let Some(resolved) = self.resolve_bare_fn_name(name) {
                    let _ = self.resolve_for_read(name);
                    let sym = self
                        .resolve_for_read(&resolved)
                        .expect("resolved function should exist");
                    let return_ty = sym.ty.clone().unwrap_or(TypeKind::Void);
                    let param_types: Vec<Type> = sym
                        .params
                        .iter()
                        .map(|p| Spanned::new(p.clone(), expr.span))
                        .collect();
                    let from = self
                        .current_function
                        .last()
                        .cloned()
                        .unwrap_or_else(|| "__program__".to_string());
                    self.add_dependency_edge(DependencyKind::Call, &from, &resolved);
                    let eval = ExprEval {
                        ty: Some(TypeKind::Fn {
                            params: param_types,
                            return_ty: Box::new(Spanned::new(return_ty, expr.span)),
                        }),
                        const_value: None,
                    };
                    self.annotate_expr(expr, &eval, reachable, Some(resolved));
                    self.reject_nested_owned_function_expression(expr, &eval);
                    return eval;
                }

                match self.resolve_for_read(name) {
                    None => {
                        self.push_error(expr.span, "S04", format!("unknown identifier '{}'", name));
                        ExprEval::default()
                    }
                    Some(sym) => {
                        if matches!(
                            sym.kind,
                            SymbolKind::Variable { .. } | SymbolKind::Parameter
                        ) && !sym.initialized
                            && self.initialization_reachable
                        {
                            self.push_error(
                                expr.span,
                                "S02",
                                format!("use of '{}' before initialization", name),
                            );
                            ExprEval {
                                ty: sym.ty,
                                const_value: None,
                            }
                        } else if matches!(sym.kind, SymbolKind::TypeName) {
                            // Type name used as expression (e.g. Array.new(), Array.from(...)).
                            // Alias symbol bodies retain display parameter names;
                            // expansion must use the hygienic authoritative table.
                            // Bare generic aliases must also satisfy their arity.
                            let nominal = TypeKind::Named {
                                name: name.clone(),
                                type_args: vec![],
                            };
                            let resolved = if sym.ty.is_some() {
                                self.source_type_at(&nominal, expr.span)
                            } else {
                                nominal
                            };
                            ExprEval {
                                ty: Some(resolved),
                                const_value: None,
                            }
                        } else if matches!(sym.kind, SymbolKind::Function) {
                            // Function name used as value → fn pointer type.
                            let return_ty = sym.ty.clone().unwrap_or(TypeKind::Void);
                            let param_types: Vec<Type> = sym
                                .params
                                .iter()
                                .map(|p| Spanned::new(p.clone(), expr.span))
                                .collect();
                            // Ensure function is reachable even if never directly called.
                            let from = self
                                .current_function
                                .last()
                                .cloned()
                                .unwrap_or_else(|| "__program__".to_string());
                            self.add_dependency_edge(DependencyKind::Call, &from, name);
                            ExprEval {
                                ty: Some(TypeKind::Fn {
                                    params: param_types,
                                    return_ty: Box::new(Spanned::new(return_ty, expr.span)),
                                }),
                                const_value: None,
                            }
                        } else {
                            ExprEval {
                                ty: sym.ty,
                                const_value: sym.const_value,
                            }
                        }
                    }
                }
            }
            ExprKind::Group(inner) => {
                // What is expected of `(None)` is expected of `None` (plan
                // C20jp).
                let expected = self.known_expected_type().cloned();
                let eval = self.type_check_expr_expected(inner, reachable, expected.as_ref());
                initialization_condition = Some(self.take_initialization_condition(inner, &eval));
                eval
            }
            // `...values` forwards a variadic parameter of the enclosing
            // function; its value is the element type (calls check the rest).
            ExprKind::Spread(inner) => {
                let eval = self.type_check_expr(inner, reachable);
                let forwards_variadic = matches!(&inner.node, ExprKind::Ident(name)
                    if self.resolve_symbol(name).is_some_and(|symbol| {
                        symbol.kind == SymbolKind::Parameter && symbol.variadic
                    }));
                if !forwards_variadic {
                    self.push_error(
                        expr.span,
                        "S08",
                        "`...` forwards only a variadic parameter of the enclosing function".to_string(),
                    );
                }
                // The parameter is a slice of its elements; each forwarded
                // element is checked against the callee's variadic type.
                match eval.ty {
                    Some(TypeKind::Slice { elem_ty }) => ExprEval {
                        ty: Some(elem_ty.node),
                        ..ExprEval::default()
                    },
                    _ => eval,
                }
            }
            ExprKind::Unary { expr: inner, op } => {
                let context = match (op, self.contextual_expected_types.last()) {
                    (UnaryOpKind::Neg | UnaryOpKind::Not, _) => self.operand_context(inner),
                    (
                        UnaryOpKind::Ref | UnaryOpKind::RefMut,
                        Some(TypeKind::Ref { inner: referent } | TypeKind::MutRef { inner: referent }),
                    ) if !matches!(self.resolve_type_aliases(&referent.node), TypeKind::Dyn { .. }) => {
                        Some(referent.node.clone())
                    }
                    _ => None,
                };
                let inner_eval = self.type_check_part(inner, reachable, context);
                if matches!(op, UnaryOpKind::Not) {
                    let mut condition = self.take_initialization_condition(inner, &inner_eval);
                    std::mem::swap(&mut condition.truthy, &mut condition.falsy);
                    initialization_condition = Some(condition);
                }

                match op {
                    UnaryOpKind::Ref | UnaryOpKind::RefMut => {
                        // `&a[i]`: an element of a fixed array place, or of
                        // a fixed array reached through a reference (plan
                        // item 53). `Array` elements are borrowed with
                        // `get_ref` (its `[]` returns a value).
                        let element_of = match &inner.node {
                            ExprKind::Index { object, indices } if indices.len() == 1 => {
                                let object_ty = self
                                    .assignment_operand_type(object)
                                    .map(|ty| self.resolve_type_aliases(&ty));
                                let fixed = |ty: &TypeKind| matches!(self.resolve_type_aliases(ty), TypeKind::Array { .. });
                                match object_ty {
                                    Some(TypeKind::Array { .. }) => Some((object.as_ref(), false)),
                                    Some(TypeKind::Ref { inner } | TypeKind::MutRef { inner }) if fixed(&inner.node) => {
                                        Some((object.as_ref(), true))
                                    }
                                    _ => None,
                                }
                            }
                            _ => None,
                        };
                        // `&grid[1][0]`: the place is reached through the
                        // outer arrays' elements.
                        let mut place = element_of.map_or(inner.as_ref(), |(object, _)| object);
                        while let ExprKind::Index { object, indices } = &place.node
                            && indices.len() == 1
                            && self
                                .assignment_operand_type(object)
                                .is_some_and(|ty| matches!(self.resolve_type_aliases(&ty), TypeKind::Array { .. }))
                        {
                            place = object;
                        }
                        let addressable = addressable_place_root(place).and_then(|name| {
                            self.resolve_symbol(name).filter(|symbol| {
                                matches!(
                                    symbol.kind,
                                    SymbolKind::Variable { .. } | SymbolKind::Parameter
                                )
                            })
                        });
                        if addressable.is_none() {
                            let message = if matches!(inner.node, ExprKind::Index { .. }) {
                                "an element is addressable only in a fixed array (`&a[i]`); borrow an `Array` element with `a.get_ref(i)`"
                            } else {
                                "address-of requires a local variable, a parameter, a field of one, or an element of a fixed array; bind a call result or temporary to a local first, and use a reference `p` itself instead of `&*p`"
                            };
                            self.push_error(inner.span, "S14", message.to_string());
                        }
                        // An element reached through a shared `&[T; N]` is
                        // read-only; through `&[T; N]!` it may be written.
                        if matches!(op, UnaryOpKind::RefMut)
                            && let Some((object, true)) = element_of
                            && self.object_reaches_shared_storage(object)
                        {
                            self.push_error(
                                inner.span,
                                "S07",
                                "exclusive address-of cannot reach an element through a shared reference `&[T; N]`".to_string(),
                            );
                        }
                        // A field reached through a shared `&T` root is read-only:
                        // `&p.field!` must not mint exclusive access from it.
                        // Any shared level counts (`&r.x!` of `r: &RW!` with
                        // `type RW = &W`, plan C20eu).
                        let through_shared_reference = matches!(&place.node, ExprKind::Field { .. })
                            && (addressable.as_ref().is_some_and(|symbol| {
                                symbol.ty.as_ref().is_some_and(|ty| self.reference_chain_has_shared_level(ty))
                            }) || self.place_reached_through_shared_reference(&place));
                        if matches!(op, UnaryOpKind::RefMut) && through_shared_reference {
                            self.push_error(
                                inner.span,
                                "S07",
                                "exclusive address-of cannot reach a field through a shared reference `&T`".to_string(),
                            );
                        } else if matches!(op, UnaryOpKind::RefMut)
                            && !addressable.is_some_and(|symbol| {
                                matches!(
                                    symbol.kind,
                                    SymbolKind::Variable { mutable: true } | SymbolKind::Parameter
                                )
                            })
                        {
                            self.push_error(
                                inner.span,
                                "S07",
                                "exclusive address-of requires a mutable local variable or parameter".to_string(),
                            );
                        }
                        if matches!(op, UnaryOpKind::RefMut)
                            && let ExprKind::Ident(name) = &strip_expr_groups(inner).node
                            && self.resolve_symbol(name).is_some_and(|symbol| {
                                symbol
                                    .attributes
                                    .iter()
                                    .any(|attribute| attribute == VARIADIC_BUFFER_REFERENCE)
                            })
                        {
                            self.push_error(
                                inner.span,
                                "S07",
                                format!(
                                    "cannot take an exclusive reference to variadic buffer reference `{name}`"
                                ),
                            );
                        }
                        // &expr → type is Ref<inner_type>
                        let ref_ty = inner_eval.ty.map(|t| {
                            let inner = Box::new(Spanned::new(t, inner.span));
                            if matches!(op, UnaryOpKind::RefMut) {
                                TypeKind::MutRef { inner }
                            } else {
                                TypeKind::Ref { inner }
                            }
                        });
                        let result = ExprEval {
                            ty: ref_ty,
                            const_value: None,
                        };
                        self.annotate_expr(expr, &result, reachable, None);
                        return result;
                    }
                    UnaryOpKind::Deref => {
                        // *expr → unwrap Ref<T> or RawPtr<T>, also through
                        // an alias of one (`type V = &i64;`, plan C20ji).
                        let operand = inner_eval.ty.as_ref().map(|ty| self.resolve_type_aliases(ty));
                        let result = match &operand {
                            Some(TypeKind::Ref { inner: t })
                            | Some(TypeKind::MutRef { inner: t }) => {
                                let pointee = self.resolve_type_aliases(&t.node);
                                let called_closure = matches!(pointee, TypeKind::Fn { .. })
                                    && self.deref_callee_span == Some((expr.span.start, expr.span.end));
                                // A `Copy` value (`@derive(Copy)` structs
                                // and enums, `Option[i32]`, `[i32; 2]`) is
                                // copied out; anything owning would be a
                                // second owner of the referent.
                                let copy_value = self.is_copy_type(&pointee) || self.is_plain_copy_array(&pointee);
                                if !copy_value
                                    && self.format_placeholder_depth > 0
                                    && self.accessed_referents.contains(&(expr.span.start, expr.span.end))
                                    && !Self::is_autoderef_value(&pointee)
                                    && matches!(strip_expr_groups(inner).node, ExprKind::Ident(_) | ExprKind::Field { .. })
                                {
                                    self.push_error(
                                        expr.span,
                                        "S10",
                                        "a placeholder cannot reach through `(*r)`; write `r.name` or `r.method()`, which reads the same value"
                                            .to_string(),
                                    );
                                    return ExprEval::default();
                                }
                                if !Self::is_autoderef_value(&pointee)
                                    && !copy_value
                                    && !called_closure
                                    && self.place_write_target_span
                                        != Some((expr.span.start, expr.span.end))
                                    && !self.names_referent_place(expr.span, &pointee)
                                {
                                    self.push_error(
                                        expr.span,
                                        "S10",
                                        format!(
                                            "cannot copy `{pointee}` out of a reference: it is not `Copy`; use it through the reference (`r.field`, a method) or clone it"
                                        ),
                                    );
                                }
                                // `*m` with `m: &&T!` (or a reference reached
                                // through a shared one) is shared (plan C20dg).
                                let shared_path = matches!(operand, Some(TypeKind::Ref { .. }))
                                    || self.place_reached_through_shared_reference(inner);
                                let ty = match self.resolve_type_aliases(&t.node) {
                                    TypeKind::MutRef { inner } if shared_path && !self.is_str_pointee(&inner.node) => {
                                        TypeKind::Ref { inner }
                                    }
                                    _ => t.node.clone(),
                                };
                                ExprEval {
                                    ty: Some(ty),
                                    const_value: None,
                                }
                            }
                            Some(TypeKind::RawPtr { inner: t, .. }) => {
                                if self.unsafe_depth == 0 {
                                    self.push_error(
                                        expr.span,
                                        "S11",
                                        "dereference of raw pointer requires unsafe block"
                                            .to_string(),
                                    );
                                }
                                ExprEval {
                                    ty: Some(t.node.clone()),
                                    const_value: None,
                                }
                            }
                            Some(other) => {
                                self.push_error(
                                    expr.span,
                                    "S11",
                                    format!("cannot dereference non-pointer type {}", other),
                                );
                                ExprEval::default()
                            }
                            None => ExprEval::default(),
                        };
                        self.annotate_expr(expr, &result, reachable, None);
                        return result;
                    }
                    UnaryOpKind::Not => {
                        if let Some(t) = &inner_eval.ty
                            && !matches!(t, TypeKind::Bool | TypeKind::Error)
                            && !Self::is_integer(t)
                        {
                            self.push_error(
                                inner.span,
                                "S06",
                                format!("! requires bool or integer, got {}", t),
                            );
                        }
                    }
                    UnaryOpKind::Neg => {
                        self.check_arithmetic_op(
                            expr.span,
                            ArithmeticOp::Negate,
                            inner_eval.ty.as_ref(),
                            None,
                        );
                        if inner_eval
                            .ty
                            .as_ref()
                            .is_some_and(|ty| Self::is_integer(&self.resolve_type_aliases(ty)))
                        {
                            self.require_language_panic();
                        }
                    }
                }

                if matches!(op, UnaryOpKind::Neg)
                    && !crate::evaluation::is_integer_literal_expression(inner)
                    && let (Some(value), Some(ty)) = (
                        inner_eval.const_value.as_ref(),
                        inner_eval.ty.as_ref().map(|ty| self.resolve_type_aliases(ty)),
                    )
                {
                    let exact = Self::exact_integer_constant(value, &ty).map(|value| -value);
                    self.check_constant_overflow(expr.span, "unary `-`", exact, Some(&ty));
                }
                let const_value = inner_eval
                    .const_value
                    .and_then(|value| Self::const_from_unary(op, value))
                    .map(|value| {
                        if crate::evaluation::is_integer_literal_expression(inner) {
                            value
                        } else {
                            self.wrap_const_integer(value, inner_eval.ty.as_ref())
                        }
                    });
                ExprEval {
                    ty: inner_eval.ty,
                    const_value,
                }
            }
            ExprKind::Cast { expr: inner, ty } => {
                let target_ty = self.resolve_type_aliases(&ty.node);
                // `Array.new() as Array[u8]` builds the type it names.
                let builds = self.builds(inner, &target_ty);
                let context = builds.then(|| target_ty.clone());
                // An operand not built as the target still guesses by it
                // (`id(Bag.of(4)) as Bag[i64]`).
                self.contextual_expected_types.push(target_ty.clone());
                // `(1 << n) as u64` shifts a `u64` (plan C20ke).
                let shift_ty = (context.is_none() && crate::evaluation::literal_operand_value(inner).is_none())
                    .then(|| self.cast_shift_type(inner, &target_ty))
                    .flatten();
                let mut inner_eval = match context.as_ref().or(shift_ty.as_ref()) {
                    Some(context) => self.type_check_expr_expected(inner, reachable, Some(context)),
                    None => self.type_check_part(inner, reachable, None),
                };
                // Which arms diverge is known only now
                // (`(if c { 1 << n } else { panic("no") }) as u64`).
                let shift_ty = shift_ty.or_else(|| {
                    (context.is_none() && crate::evaluation::literal_operand_value(inner).is_none())
                        .then(|| self.cast_shift_type(inner, &target_ty))
                        .flatten()
                });
                if let Some(shift_ty) = shift_ty
                    && self.is_untyped_integer(inner)
                {
                    inner_eval.const_value = self.type_untyped_integer(inner, &shift_ty);
                    inner_eval.ty = Some(shift_ty);
                }
                self.contextual_expected_types.pop();
                if matches!(inner_eval.ty, Some(TypeKind::Bool))
                    && matches!(target_ty, TypeKind::Bool)
                {
                    initialization_condition =
                        Some(self.take_initialization_condition(inner, &inner_eval));
                }
                // Match on the source with aliases resolved, as the target:
                // `g as fn(&W!) &W!` of `g: FW` is an identity cast.
                let source_ty = inner_eval.ty.as_ref().map(|ty| self.resolve_type_aliases(ty));
                let allowed = source_ty
                    .as_ref()
                    .is_some_and(|source| self.cast_is_allowed(source, &target_ty));
                if allowed && let Some(source) = &source_ty {
                    self.defer_value_use(expr.span, ValueUse::Cast, &target_ty, source);
                    // An owned value cast to its own type is that value: as
                    // a cast it counted as a borrow of the place it reads
                    // (`q: q.h as Hk`, plan C20iv).
                    // A fixed array's length is not known yet here, and a
                    // generic value being built needs the type it names.
                    let names_arguments =
                        builds && matches!(&target_ty, TypeKind::Named { type_args, .. } if !type_args.is_empty());
                    if self.format_placeholder_depth == 0
                        && !names_arguments
                        && matches!(source, TypeKind::Named { .. })
                        && source.to_string() == target_ty.to_string()
                        && !source.to_string().contains(';')
                        && !self.is_copy_type(source)
                    {
                        self.identity_casts.push(expr.span);
                    }
                }
                // An operand of an unknown type was reported with it.
                if !allowed && !matches!(source_ty, Some(TypeKind::Error)) {
                    let src_name = inner_eval
                        .ty
                        .as_ref()
                        .map(|t| format!("{}", t))
                        .unwrap_or_else(|| "<unknown>".to_string());
                    let hint = if matches!(source_ty, Some(TypeKind::Ref { .. } | TypeKind::MutRef { .. }))
                        && matches!(target_ty, TypeKind::Ref { .. } | TypeKind::MutRef { .. })
                    {
                        ": references do not cast; pass the reference itself (`&T!` lends as `&T`)"
                    } else {
                        ""
                    };
                    self.push_error(
                        expr.span,
                        "S06",
                        format!("invalid cast from {} to {}{hint}", src_name, target_ty),
                    );
                }
                if (matches!(&target_ty, TypeKind::CFn { .. })
                    || matches!(source_ty.as_ref(), Some(TypeKind::CFn { .. })))
                    && self.unsafe_depth == 0
                {
                    self.push_error(
                        expr.span,
                        "S11",
                        "casting a raw C function pointer requires unsafe context".to_string(),
                    );
                }
                // `(18446744073709551615 + 1) as u8` names the type itself.
                let wide = crate::evaluation::literal_operand_value(inner)
                    .filter(|value| (Self::is_integer(&target_ty) || Self::is_float(&target_ty)) && Self::literal_integer_type(*value).is_none());
                if wide.is_some() {
                    self.forget_wide_constants(inner.span);
                }
                let const_value = match (inner_eval.const_value, inner_eval.ty.as_ref()) {
                    _ if let Some(value) = wide.filter(|_| Self::is_float(&target_ty)) => {
                        Self::const_numeric_cast(ConstValue::Float(value as f64), &TypeKind::Float64, &target_ty)
                    }
                    (Some(value), Some(source)) => {
                        Self::const_numeric_cast(value, &self.resolve_type_aliases(source), &target_ty)
                    }
                    (value, _) => value,
                };
                ExprEval {
                    ty: Some(target_ty),
                    const_value,
                }
            }
            ExprKind::Binary { left, op, right } => 'binary: {
                let compares = matches!(
                    op,
                    BinOpKind::Lt | BinOpKind::Gt | BinOpKind::LtEq | BinOpKind::GtEq | BinOpKind::EqEq | BinOpKind::NotEq
                );
                let context = if compares { None } else { self.operand_context(left) };
                let left_eval = self.type_check_part(left, reachable, context);
                let context = if compares { None } else { self.operand_context(right) };
                let right_eval = if matches!(op, BinOpKind::AndAnd | BinOpKind::OrOr) {
                    let left_condition = self.take_initialization_condition(left, &left_eval);
                    let fallback = self.initialization_snapshot();
                    let input = if matches!(op, BinOpKind::AndAnd) {
                        left_condition.truthy.as_ref()
                    } else {
                        left_condition.falsy.as_ref()
                    };
                    self.restore_initialization(input.unwrap_or(&fallback));
                    let previous_reachable = self.initialization_reachable;
                    self.initialization_reachable &= input.is_some();
                    let eval = self.type_check_part(right, reachable, context);
                    let right_condition = if input.is_some() {
                        self.take_initialization_condition(right, &eval)
                    } else {
                        InitializationCondition::default()
                    };
                    self.initialization_reachable = previous_reachable;
                    let condition = if matches!(op, BinOpKind::AndAnd) {
                        let mut falsy = left_condition.falsy;
                        join_initialization(&mut falsy, right_condition.falsy);
                        InitializationCondition {
                            truthy: right_condition.truthy,
                            falsy,
                        }
                    } else {
                        let mut truthy = left_condition.truthy;
                        join_initialization(&mut truthy, right_condition.truthy);
                        InitializationCondition {
                            truthy,
                            falsy: right_condition.falsy,
                        }
                    };
                    self.restore_initialization(condition.normal().as_ref().unwrap_or(&fallback));
                    initialization_condition = Some(condition);
                    eval
                } else {
                    self.type_check_part(right, reachable, context)
                };
                if let Some(eval) = self.operator_call(expr.span, op, &left_eval, &right_eval) {
                    break 'binary eval;
                }

                let mut left_eval = left_eval;
                let mut right_eval = right_eval;
                if matches!(op, BinOpKind::Shl | BinOpKind::Shr) {
                    // The literal of `1 << n` takes the type expected of the
                    // shift (`const y: u64 = 1 << n`), plan C20ke.
                    if let Some(value) = Self::shifted_literal(expr)
                        && let Some(expected) = self.known_expected_type().cloned()
                        && let expected = self.resolve_type_aliases(&expected)
                    {
                        if Self::is_integer(&expected) {
                            self.check_integer_literal_range(left, value, &expected);
                            left_eval.ty = Some(expected);
                        } else if self.is_bare_type_parameter(&expected) {
                            self.defer_integer_literals_for_type_parameter(left, &expected);
                            left_eval.ty = Some(expected);
                        }
                    }
                } else if !matches!(op, BinOpKind::Pow | BinOpKind::AndAnd | BinOpKind::OrOr) {
                    self.type_integers_beside_each_other(op, (left, &mut left_eval), (right, &mut right_eval));
                }
                self.check_binary_signedness(expr.span, op, left, right, &left_eval, &right_eval);
                let requirement = match op {
                    BinOpKind::Add
                    | BinOpKind::Sub
                    | BinOpKind::Mul
                    | BinOpKind::Div
                    | BinOpKind::Mod
                    | BinOpKind::BitAnd
                    | BinOpKind::BitOr
                    | BinOpKind::BitXor
                    | BinOpKind::Shl
                    | BinOpKind::Shr => Some(ArithmeticOp::Binary(op.clone())),
                    BinOpKind::Lt | BinOpKind::LtEq | BinOpKind::Gt | BinOpKind::GtEq => {
                        Some(ArithmeticOp::Ordering(op.clone()))
                    }
                    _ => None,
                };
                if let Some(requirement) = requirement {
                    let (left_literal, right_literal) = (self.is_untyped_integer(left), self.is_untyped_integer(right));
                    self.check_arithmetic_operands(
                        expr.span,
                        requirement,
                        (left_eval.ty.as_ref(), left_literal),
                        (right_eval.ty.as_ref(), right_literal),
                    );
                    self.mark_arithmetic_operand_autoderef(left, left_eval.ty.as_ref());
                    self.mark_arithmetic_operand_autoderef(right, right_eval.ty.as_ref());
                }
                if matches!(op, BinOpKind::Pow) {
                    self.mark_arithmetic_operand_autoderef(left, left_eval.ty.as_ref());
                    self.mark_arithmetic_operand_autoderef(right, right_eval.ty.as_ref());
                    self.check_power_expression(expr.span, left, right, &left_eval, &right_eval)
                } else {
                    if matches!(op, BinOpKind::EqEq | BinOpKind::NotEq) {
                        self.check_callback_comparison(expr.span, left, &left_eval, right, &right_eval);
                        // `x == 1` and `x == y` of `x: T`, `y: i64` compare
                        // slot bits: per specialization, a literal is an
                        // integer `T` (or the null `0`), and numbers compare
                        // only within their family (plan C20gf).
                        for (param_side, param_eval, other, other_eval) in [(left, &left_eval, right, &right_eval), (right, &right_eval, left, &left_eval)] {
                            let _ = param_side;
                            let (Some(param_ty), Some(other_ty)) = (&param_eval.ty, &other_eval.ty) else {
                                continue;
                            };
                            if !self.is_bare_type_parameter(param_ty) || self.is_bare_type_parameter(other_ty) {
                                continue;
                            }
                            let other_resolved = self.resolve_type_aliases(other_ty);
                            if crate::evaluation::integer_literal_value(other).is_some() {
                                self.defer_integer_literals_for_type_parameter(other, param_ty);
                            } else if Self::is_integer(&other_resolved) || Self::is_float(&other_resolved) {
                                self.check_arithmetic_op(
                                    expr.span,
                                    ArithmeticOp::Ordering(op.clone()),
                                    param_eval.ty.as_ref(),
                                    other_eval.ty.as_ref(),
                                );
                            }
                        }
                    }
                    // `1.5 + 2`, `2 * x` and `x < 2` of `x: f64` take the
                    // literal as the other operand's float; `x + n` of
                    // `n: i64` is S01 (C20fq).
                    let mut integer_value_beside_float = None;
                    if matches!(
                        op,
                        BinOpKind::Add
                            | BinOpKind::Sub
                            | BinOpKind::Mul
                            | BinOpKind::Div
                            | BinOpKind::Mod
                            | BinOpKind::EqEq
                            | BinOpKind::NotEq
                            | BinOpKind::Lt
                            | BinOpKind::LtEq
                            | BinOpKind::Gt
                            | BinOpKind::GtEq
                    ) {
                        let right_ty = right_eval.ty.clone();
                        let left_ty = left_eval.ty.clone();
                        integer_value_beside_float = self
                            .integer_operand_as_float(left, &mut left_eval, right_ty.as_ref())
                            .and_then(|()| self.integer_operand_as_float(right, &mut right_eval, left_ty.as_ref()))
                            .err();
                    }
                    let ty = if let Some(float_ty) = integer_value_beside_float {
                        let (left_ty, right_ty) = (
                            left_eval.ty.as_ref().map_or("?".to_string(), ToString::to_string),
                            right_eval.ty.as_ref().map_or("?".to_string(), ToString::to_string),
                        );
                        self.push_error(
                            expr.span,
                            "S01",
                            format!(
                                "type mismatch in binary op: {left_ty} vs {right_ty}; an integer value is not a float, convert it explicitly with `as {float_ty}`"
                            ),
                        );
                        matches!(
                            op,
                            BinOpKind::EqEq
                                | BinOpKind::NotEq
                                | BinOpKind::Lt
                                | BinOpKind::LtEq
                                | BinOpKind::Gt
                                | BinOpKind::GtEq
                        )
                        .then_some(TypeKind::Bool)
                    } else {
                        self.infer_binary_type(expr.span, op, &left_eval.ty, &right_eval.ty)
                    };
                    let width_operand = crate::evaluation::arithmetic_width_operand(op, left, right, |operand| {
                        let eval = if std::ptr::eq(operand, left.as_ref()) { &left_eval } else { &right_eval };
                        let ty = match self.resolve_type_aliases(eval.ty.as_ref()?) {
                            TypeKind::Ref { inner } | TypeKind::MutRef { inner } => self.resolve_type_aliases(&inner.node),
                            ty => ty,
                        };
                        Self::integer_bits(&ty)
                    });
                    // `1 + x` has the type of `x`: integer literals are `i32`
                    // only for want of a typed operand. So it is of `x: T`.
                    let ty = match (&ty, &right_eval.ty) {
                        (Some(result), Some(right_ty))
                            if width_operand.is_some_and(|operand| {
                                std::ptr::eq(operand, right.as_ref())
                            }) && Self::is_integer(&self.resolve_type_aliases(result))
                                && (Self::is_integer(&self.resolve_type_aliases(right_ty))
                                    || self.is_bare_type_parameter(right_ty)) =>
                        {
                            Some(right_ty.clone())
                        }
                        // `0.0 - value` has the float type of `value`.
                        (Some(result), Some(right_ty))
                            if crate::evaluation::is_float_literal_expression(left)
                                && Self::is_float(&self.resolve_type_aliases(result))
                                && (Self::is_float(&self.resolve_type_aliases(right_ty))
                                    || self.is_bare_type_parameter(right_ty)) =>
                        {
                            Some(right_ty.clone())
                        }
                        _ => ty,
                    };
                    self.mark_binary_autoderef(left, &left_eval.ty, right, &right_eval.ty);
                    let const_value = if let (Some(lhs), Some(rhs)) =
                        (&left_eval.const_value, &right_eval.const_value)
                    {
                        let signedness = width_operand.and_then(|operand| {
                            if std::ptr::eq(operand, left.as_ref()) {
                                left_eval.ty.as_ref()
                            } else {
                                right_eval.ty.as_ref()
                            }
                        });
                        if width_operand.is_some()
                            && let Some(result_ty) =
                                ty.as_ref().map(|ty| self.resolve_type_aliases(ty))
                            && let (Some(a), Some(b)) = (
                                Self::exact_integer_constant(lhs, &result_ty),
                                Self::exact_integer_constant(rhs, &result_ty),
                            )
                        {
                            let (name, exact) = match op {
                                BinOpKind::Add => ("`+`", a.checked_add(b)),
                                BinOpKind::Sub => ("`-`", a.checked_sub(b)),
                                BinOpKind::Mul => ("`*`", Some(a.saturating_mul(b))),
                                BinOpKind::Div if b != 0 => ("`/`", a.checked_div(b)),
                                _ => ("", None),
                            };
                            self.check_constant_overflow(expr.span, name, exact, Some(&result_ty));
                        }
                        // `type U = u64` divides and compares as unsigned
                        // (plan C20kg).
                        let signedness =
                            signedness.or(left_eval.ty.as_ref()).map(|ty| self.resolve_type_aliases(ty));
                        Self::const_from_binary(op, lhs, rhs, signedness.as_ref())
                            .map(|value| match width_operand {
                                Some(_) => self.wrap_const_integer(value, ty.as_ref()),
                                None => value,
                            })
                    } else {
                        self.check_math_identities(expr.span, op, &left_eval, &right_eval)
                    };
                    ExprEval { ty, const_value }
                }
            }
            ExprKind::Assign { target, value } => {
                let target_eval = if assignment_ident(target).is_none() {
                    let mut place = target.as_ref();
                    while let ExprKind::Group(inner) = &place.node {
                        place = inner;
                    }
                    let previous = self
                        .place_write_target_span
                        .replace((place.span.start, place.span.end));
                    let target_eval = self.type_check_part(target, reachable, None);
                    self.place_write_target_span = previous;
                    Some(target_eval)
                } else {
                    None
                };
                let assignment_expected = target_eval
                    .as_ref()
                    .and_then(|eval| eval.ty.clone())
                    .or_else(|| {
                        if let Some(name) = assignment_ident(target) {
                            let resolved = self
                                .resolve_bare_foreign_global_name(name)
                                .unwrap_or_else(|| name.to_string());
                            self.resolve_symbol(&resolved).and_then(|symbol| symbol.ty)
                        } else {
                            None
                        }
                    });
                self.analyze_assign_target(target);
                let value_eval =
                    self.type_check_expr_expected(value, reachable, assignment_expected.as_ref());
                let mut value_condition = self.take_initialization_condition(value, &value_eval);
                // Rebinding a local to a variadic buffer is checked below.
                let rebinds_local = assignment_ident(target).is_some();
                self.allowing_variadic_buffer_binding = rebinds_local;

                if let (Some(target_eval), Some(value_ty)) = (&target_eval, &value_eval.ty)
                    && let Some(target_ty) = &target_eval.ty
                    && !self.check_expr_compat(value, target_ty, value_ty)
                {
                    self.push_error(
                        target.span,
                        "S01",
                        format!(
                            "type mismatch in {}: expected {}, got {}",
                            if matches!(target.node, ExprKind::Index { .. }) {
                                "indexed assignment"
                            } else {
                                "assignment"
                            },
                            target_ty,
                            value_ty
                        ),
                    );
                }

                self.allowing_variadic_buffer_binding = rebinds_local;
                if let Some(name) = assignment_ident(target) {
                    let resolved = self
                        .resolve_bare_foreign_global_name(name)
                        .unwrap_or_else(|| name.to_string());
                    if let Some(sym) = self.resolve_symbol(&resolved)
                        && let (Some(var_ty), Some(val_ty)) = (&sym.ty, &value_eval.ty)
                    {
                        if sym
                            .attributes
                            .iter()
                            .any(|attribute| attribute == VARIADIC_BUFFER_REFERENCE)
                            && !self.is_variadic_buffer_reference(value)
                        {
                            self.push_error(
                                value.span,
                                "S07",
                                format!(
                                    "cannot rebind variadic buffer reference `{name}` to another slice; bind a separate variable instead"
                                ),
                            );
                        } else if !sym
                            .attributes
                            .iter()
                            .any(|attribute| attribute == VARIADIC_BUFFER_REFERENCE)
                            && self.is_variadic_buffer_reference(value)
                        {
                            self.push_error(
                                value.span,
                                "S07",
                                format!(
                                    "cannot assign a variadic buffer reference to `{name}`; bind `&items!` directly to a dedicated local variable"
                                ),
                            );
                        }
                        if matches!(self.resolve_type_aliases(var_ty), TypeKind::Fn { .. })
                            && expression_is_ident(value, name)
                        {
                            self.push_error(
                                value.span,
                                "S10",
                                format!(
                                    "self-assignment of owned function value `{name}` would destroy its environment"
                                ),
                            );
                        }
                        if !self.check_expr_compat(value, var_ty, val_ty) {
                            self.push_error(
                                target.span,
                                "S01",
                                format!(
                                    "type mismatch in assignment: expected {}, got {}",
                                    var_ty, val_ty
                                ),
                            );
                        }
                        // A rebound reference takes a value the borrow checker
                        // can attribute, like its initializer.
                        if matches!(
                            self.resolve_type_aliases(var_ty),
                            TypeKind::Ref { ref inner } | TypeKind::MutRef { ref inner }
                                if !matches!(inner.node, TypeKind::Str)
                        ) && !is_lexical_reference_expr(value)
                        {
                            self.push_error(
                                value.span,
                                "S10",
                                format!(
                                    "reference `{name}` must be rebound directly to a local, parameter, or existing reference"
                                ),
                            );
                        }
                    }

                    self.mark_initialized(name);
                    self.initialize_condition_binding(name, &mut value_condition);
                    // Mutable assignments may occur on only one control-flow
                    // path (or in a loop that executes zero times). Treating
                    // the assigned literal as globally constant makes later
                    // branches unsound. The bytecode dataflow pass still folds
                    // values where reaching definitions prove constancy.
                    self.set_symbol_const_value(name, None);
                }
                self.allowing_variadic_buffer_binding = false;

                initialization_condition = Some(value_condition);
                // Never propagate const_value from an assign expression — the assign
                // has a side effect that must not be eliminated by const-folding.
                // Its value is the target's: `(x = K { .. }).nx()` of `x: dyn
                // Mu` read the trait object as a `K` (plan C20hy).
                let ty = match value_eval.ty {
                    Some(ty @ (TypeKind::Error | TypeKind::Never)) => Some(ty),
                    Some(ty) => assignment_expected.or(Some(ty)),
                    None => None,
                };
                ExprEval {
                    ty,
                    const_value: None,
                }
            }
            ExprKind::Call {
                callee,
                type_args,
                args,
                named_args,
            } => {
                self.record_ownership_call_site(expr.span, None);
                for type_arg in type_args {
                    // References are tracked through inferred and explicit
                    // type arguments alike (`id[&i32](&x)`, D-038 item 8).
                    if self.unsupported_declared_function_value(&self.resolve_type_aliases(&type_arg.node)) {
                        self.push_error(
                            type_arg.span,
                            "S10",
                            "a Quazi function value cannot be a type argument inside a C function pointer type or a C flexible array member".to_string(),
                        );
                    }
                }
                if let ExprKind::Ident(name) = &callee.node
                    && let Some(symbol) = self.resolve_symbol(name)
                {
                    self.require_initialized(name, &symbol, callee.span);
                }
                // Calling a closure through a reference (`(*r)()`) only reads
                // its environment: the dereference does not materialize it.
                let mut callee_place = callee.as_ref();
                while let ExprKind::Group(inner) = &callee_place.node {
                    callee_place = inner;
                }
                let deref_callee = matches!(callee_place.node, ExprKind::Unary { op: UnaryOpKind::Deref, .. })
                    .then_some((callee_place.span.start, callee_place.span.end));
                let previous_callee = std::mem::replace(&mut self.deref_callee_span, deref_callee);
                // The type expected of the call is not its callee's
                // (`const n: i64 = (if c { inc } else { dec })(4)`).
                let indirect_callee = (!matches!(callee.node, ExprKind::Ident(_)))
                    .then(|| self.type_check_apart(callee, reachable));
                self.deref_callee_span = previous_callee;
                let contextual_signature = if let ExprKind::Ident(name) = &callee.node {
                    if let Some(resolved) = self.resolve_bare_fn_name(name) {
                        self.resolve_symbol(&resolved).map(|symbol| {
                            let substitution: std::collections::HashMap<String, TypeKind> = symbol
                                .generic_params
                                .iter()
                                .zip(type_args.iter())
                                .map(|(param, arg)| (param.clone(), arg.node.clone()))
                                .collect();
                            let params = symbol
                                .params
                                .iter()
                                .map(|param| {
                                    contextual_call_parameter(
                                        param,
                                        &symbol.generic_params,
                                        &substitution,
                                    )
                                })
                                .collect::<Vec<_>>();
                            let names = self
                                .fn_param_names
                                .get(&resolved)
                                .cloned()
                                .unwrap_or_default();
                            (params, names)
                        })
                    } else {
                        self.resolve_symbol(name).and_then(|symbol| {
                            let fn_ty = symbol.ty.as_ref()?;
                            let TypeKind::Fn { params, .. } = self.resolve_type_aliases(fn_ty)
                            else {
                                return None;
                            };
                            Some((
                                params.into_iter().map(|param| param.node).collect(),
                                Vec::new(),
                            ))
                        })
                    }
                } else {
                    // `(h.f)(..)`: the parameters of the called value's type.
                    indirect_callee
                        .as_ref()
                        .and_then(|callee| callee.ty.as_ref())
                        .and_then(|ty| match self.resolve_type_aliases(ty) {
                            TypeKind::Fn { params, .. } => {
                                Some((params.into_iter().map(|param| param.node).collect(), Vec::new()))
                            }
                            _ => None,
                        })
                };
                let template_callee = match &callee.node {
                    ExprKind::Ident(name) => self.resolve_bare_fn_name(name),
                    _ => None,
                };
                // Errors of the arguments make the call wrong already.
                let errors_before_arguments = self.errors.len();
                self.note_format_template(template_callee.as_deref(), args, named_args, false);
                // A generic function called without type arguments with a
                // closure argument (`map(|a| a + 1, 3)`): the closure is
                // checked after the other arguments fixed its `T`.
                let callee_symbol = template_callee.as_deref().and_then(|name| self.resolve_symbol(name));
                self.reject_unsupported_spread(callee_symbol.as_ref(), false, args, named_args);
                let generic_closure_call = template_callee
                    .as_deref()
                    .filter(|_| type_args.is_empty() && named_args.is_empty())
                    .filter(|_| args.iter().any(|arg| matches!(strip_expr_groups(arg).node, ExprKind::Closure { .. })))
                    .and_then(|name| self.resolve_symbol(name))
                    .filter(|symbol| !symbol.generic_params.is_empty())
                    .map(|symbol| (symbol.params.clone(), symbol.generic_params.clone()));
                let arg_evals = if let Some((raw_params, binders)) = generic_closure_call {
                    self.type_check_generic_closure_arguments(args, reachable, &raw_params, &binders)
                } else {
                    self.type_check_call_arguments(
                        args,
                        named_args,
                        reachable,
                        contextual_signature
                            .as_ref()
                            .map(|(params, names)| (params.as_slice(), names.as_slice())),
                        template_callee.as_deref(),
                    )
                };

                if let ExprKind::Ident(name) = &callee.node {
                    // Resolve the name, taking into account namespacing for the current module.
                    let resolved_name = self.resolve_bare_fn_name(name);
                    let _ = self.resolve_for_read(name);

                    if let Some(resolved) = &resolved_name {
                        let sym = self
                            .resolve_for_read(resolved)
                            .expect("resolved function should exist");

                        // Generic source bodies are checked against their declared
                        // template. Their concrete artifact effects remain outside
                        // D-014; this retains the pre-existing source-only
                        // reference-capability rule without trusting QZI.
                        let literals: Vec<bool> = args.iter().map(Self::is_literal_argument).collect();
                        let inert = args.iter().chain(named_args.iter().map(|(_, value)| value)).all(Self::is_inert_argument)
                            || self.is_inert_format_call(resolved, &literals, !named_args.is_empty());
                        self.record_source_call_effect(if inert {
                            OwnershipCallEffect::Inert
                        } else {
                            OwnershipCallEffect::Direct(resolved.clone())
                        });
                        if !inert {
                            let spans = args.iter().chain(named_args.iter().map(|(_, value)| value)).map(|arg| arg.span).collect();
                            self.record_typed_inert_candidate(expr.span, None, spans, None);
                        }

                        // Library functions require explicit import-by-name to be called unqualified.
                        // Exception: library code calling other library code is always allowed.
                        let caller_is_library = self
                            .current_function
                            .last()
                            .map(|f| self.library_fn_names.contains(f.as_str()))
                            .unwrap_or(false);
                        // Any function of a module may call its own siblings,
                        // whether or not the caller itself is public.
                        let same_module = self
                            .current_module_path
                            .as_ref()
                            .is_some_and(|module| *resolved == format!("{module}.{name}"));
                        // A zero-width callee is a D-035 operator lowered
                        // into a prelude call by the compiler.
                        let lowered_operator = callee.span.start == callee.span.end;
                        if self.library_fn_names.contains(resolved.as_str())
                            && !self.explicitly_imported_fns.contains_key(name.as_str())
                            && !caller_is_library
                            && !same_module
                            && !lowered_operator
                        {
                            self.push_error(
                                callee.span,
                                "S04",
                                format!(
                                    "'{}' is not in scope; use qualified access or add 'import ...{};'",
                                    name, name
                                ),
                            );
                            return ExprEval::default();
                        }

                        if !named_args.is_empty() {
                            self.validate_named_args(
                                callee.span,
                                resolved,
                                named_args,
                                args.len(),
                            );
                        }
                        let mut uninferred = Vec::new();
                        let inferred_type_args = if type_args.is_empty() {
                            let ordered = self.slot_ordered_evals(
                                resolved,
                                &sym,
                                args.len(),
                                named_args,
                                &arg_evals,
                            );
                            let inferred = self.infer_call_type_args(&sym, &ordered, expr.span);
                            if inferred.is_none() {
                                uninferred = self.uninferred_type_params(resolved, &sym, &ordered);
                            }
                            inferred
                        } else {
                            None
                        };
                        let mut eval = self.check_function_call(
                            resolved,
                            callee.span,
                            expr.span,
                            args,
                            named_args,
                            &arg_evals,
                            &sym,
                            inferred_type_args.as_deref().unwrap_or(type_args),
                        );
                        let written = match &callee.node {
                            ExprKind::Ident(written) => written.as_str(),
                            _ => resolved.rsplit('.').next().unwrap_or(resolved),
                        };
                        if !uninferred.is_empty() {
                            let inherited_error = Self::call_arguments(args, named_args)
                                .zip(&arg_evals)
                                .any(|(arg, eval)| self.argument_inherits_an_error(arg, eval));
                            let hint = self.uninferred_type_args_hint(written, resolved, &uninferred, sym.ty.as_ref());
                            self.reject_uninferred_type_args(written, &uninferred, inherited_error, errors_before_arguments, &hint, expr.span);
                            // Whether or not an earlier error stands for it, the
                            // result names no type of the callee.
                            eval.ty = eval.ty.as_ref().map(|ty| Self::unbound_result_type(ty, &uninferred));
                        }
                        self.check_inferred_qo_arguments(
                            resolved,
                            &sym,
                            args,
                            named_args,
                            &arg_evals,
                            inferred_type_args.as_deref().unwrap_or(type_args),
                        );
                        self.annotate_expr(expr, &eval, reachable, Some(resolved.clone()));
                        if let Some(inferred) = inferred_type_args
                            && let Some(annotation) = self.annotated_exprs.last_mut()
                        {
                            annotation.inferred_type_args =
                                inferred.into_iter().map(|arg| arg.node).collect();
                        }
                        self.reject_nested_owned_function_expression(expr, &eval);
                        return eval;
                    }

                    // Not resolved as a function — fall through to generic symbol lookup
                    // for variables, parameters, function-pointer values, etc.
                    let Some(sym) = self.resolve_for_read(name) else {
                        self.record_source_call_effect(OwnershipCallEffect::Opaque);
                        self.push_error(
                            callee.span,
                            "S04",
                            format!("unknown identifier '{}'", name),
                        );
                        return ExprEval::default();
                    };

                    // Function pointer variable or other callable expression.
                    if let Some(ref fn_ty) = sym.ty
                        && let resolved @ (TypeKind::Fn { .. } | TypeKind::CFn { .. }) =
                            self.resolve_type_aliases(fn_ty)
                    {
                        if self.reject_named_args_of_function_value(named_args) {
                            return ExprEval::default();
                        }
                        self.record_indirect_call_effect(&resolved);
                        self.annotate_expr(
                            callee,
                            &ExprEval {
                                ty: Some(resolved.clone()),
                                const_value: None,
                            },
                            reachable,
                            None,
                        );
                        let (params, return_ty, is_c) = match resolved {
                            TypeKind::Fn { params, return_ty } => (params, return_ty, false),
                            TypeKind::CFn { params, return_ty } => (params, return_ty, true),
                            _ => unreachable!(),
                        };
                        if is_c && self.unsafe_depth == 0 {
                            self.push_error(
                                expr.span,
                                "S11",
                                "calling a C function pointer requires unsafe context".to_string(),
                            );
                        }
                        let expected_count = params.len();
                        let actual_count = arg_evals.len();
                        if actual_count != expected_count {
                            self.push_error(
                                expr.span,
                                "S10",
                                format!(
                                    "expected {} argument(s), got {}",
                                    expected_count, actual_count
                                ),
                            );
                            return ExprEval::default();
                        }
                        for (index, ((param, arg_eval), arg)) in
                            params.iter().zip(&arg_evals).zip(args).enumerate()
                        {
                            if let Some(actual) = &arg_eval.ty
                                && !self.check_argument_compat(arg, &param.node, actual)
                            {
                                self.push_error(
                                    self.written_argument_span(arg),
                                    "S08",
                                    format!(
                                        "arg {}: expected {}, got {}{}",
                                        index + 1,
                                        param.node,
                                        actual,
                                        self.dyn_impl_target_note(&param.node, actual)
                                    ),
                                );
                            }
                        }
                        let eval = ExprEval {
                            ty: Some(return_ty.node.clone()),
                            const_value: None,
                        };
                        self.annotate_expr(expr, &eval, reachable, None);
                        self.reject_nested_owned_function_expression(expr, &eval);
                        return eval;
                    }

                    let msg = if let Some(ref path) = sym.import_path {
                        let module_path = path
                            .rsplit_once('.')
                            .map(|(prefix, _)| prefix.to_string())
                            .unwrap_or_else(|| path.clone());
                        format!("'{}' is not exported by '{}'", name, module_path)
                    } else {
                        format!("cannot call '{}': not a function", name)
                    };
                    self.record_source_call_effect(OwnershipCallEffect::Opaque);
                    self.push_error(callee.span, "S04", msg);
                    return ExprEval::default();
                } else {
                    let callee_eval = indirect_callee.expect("checked indirect callee");
                    if matches!(callee_eval.ty, Some(TypeKind::Fn { .. } | TypeKind::CFn { .. }))
                        && self.reject_named_args_of_function_value(named_args)
                    {
                        return ExprEval::default();
                    }
                    match callee_eval.ty.as_ref() {
                        Some(ty @ TypeKind::Fn { .. }) => self.record_indirect_call_effect(&ty.clone()),
                        _ => self.record_source_call_effect(OwnershipCallEffect::Opaque),
                    }
                    match callee_eval.ty.as_ref() {
                        Some(resolved @ (TypeKind::Fn { .. } | TypeKind::CFn { .. })) => {
                            let (params, return_ty, is_c) = match resolved {
                                TypeKind::Fn { params, return_ty } => (params, return_ty, false),
                                TypeKind::CFn { params, return_ty } => (params, return_ty, true),
                                _ => unreachable!(),
                            };
                            if is_c && self.unsafe_depth == 0 {
                                self.push_error(
                                    expr.span,
                                    "S11",
                                    "calling a C function pointer requires unsafe context"
                                        .to_string(),
                                );
                            }
                            let expected_count = params.len();
                            let actual_count = arg_evals.len();
                            if actual_count != expected_count {
                                self.push_error(
                                    expr.span,
                                    "S10",
                                    format!(
                                        "expected {} argument(s), got {}",
                                        expected_count, actual_count
                                    ),
                                );
                                return ExprEval::default();
                            }
                            for (index, ((param, arg_eval), arg)) in
                                params.iter().zip(&arg_evals).zip(args).enumerate()
                            {
                                if let Some(actual) = &arg_eval.ty
                                    && !self.check_argument_compat(arg, &param.node, actual)
                                {
                                    self.push_error(
                                        self.written_argument_span(arg),
                                        "S08",
                                        format!(
                                            "arg {}: expected {}, got {}{}",
                                            index + 1,
                                            param.node,
                                            actual,
                                            self.dyn_impl_target_note(&param.node, actual)
                                        ),
                                    );
                                }
                            }
                            ExprEval {
                                ty: Some(return_ty.node.clone()),
                                const_value: None,
                            }
                        }
                        Some(other) => {
                            self.push_error(
                                callee.span,
                                "S10",
                                format!("cannot call value of type {}", other),
                            );
                            ExprEval::default()
                        }
                        None => ExprEval::default(),
                    }
                }
            }
            ExprKind::MethodCall {
                object,
                method,
                type_args,
                args,
                named_args,
            } => {
                // `Trait.method(value)` has no lowering (codegen failed with an
                // internal error); trait methods are called on the value.
                if let ExprKind::Ident(trait_name) = &object.node
                    && self.trait_method_signatures.contains_key(trait_name)
                    && !self.resolve_symbol(trait_name).is_some_and(|symbol| {
                        matches!(symbol.kind, SymbolKind::Variable { .. } | SymbolKind::Parameter)
                    })
                {
                    self.push_error(
                        expr.span,
                        "S06",
                        format!(
                            "trait methods are called on a value, not through the trait: write `value.{method}(...)` instead of `{trait_name}.{method}(value, ...)`"
                        ),
                    );
                    for arg in args {
                        self.type_check_expr(arg, reachable);
                    }
                    return ExprEval::default();
                }
                self.record_ownership_call_site(expr.span, None);
                // Resolved to a direct effect after checking when the target
                // is statically dispatched (D-031); dynamic dispatch stays opaque.
                self.record_method_call_effect(expr.span);
                {
                    let spans = args.iter().chain(named_args.iter().map(|(_, value)| value)).map(|arg| arg.span).collect();
                    // A type, enum or module path is no argument.
                    let path = matches!(&object.node, ExprKind::Ident(name) if !self.resolve_symbol(name).is_some_and(|symbol| {
                        matches!(symbol.kind, SymbolKind::Variable { .. } | SymbolKind::Parameter)
                    }));
                    let path_target = match &object.node {
                        ExprKind::Ident(name) if path && (self.struct_defs.contains_key(name) || self.enums.contains_key(name)) => {
                            Some(format!("{name}.{method}"))
                        }
                        // The target when the receiver is a text
                        // (`v.len()`, plan C20ni).
                        _ if !path => Some(format!("str.{method}")),
                        _ => None,
                    };
                    self.record_typed_inert_candidate(expr.span, (!path).then_some(object.span), spans, path_target);
                }
                if args.iter().chain(named_args.iter().map(|(_, value)| value)).all(Self::is_inert_argument) {
                    self.inert_method_calls.insert((expr.span.start, expr.span.end), Self::is_inert_argument(object));
                } else {
                    self.format_method_calls.insert(
                        (expr.span.start, expr.span.end),
                        (args.iter().map(Self::is_literal_argument).collect(), !named_args.is_empty()),
                    );
                }
                for type_arg in type_args {
                    // References are tracked through inferred and explicit
                    // type arguments alike (`id[&i32](&x)`, D-038 item 8).
                    if self.unsupported_declared_function_value(&self.resolve_type_aliases(&type_arg.node)) {
                        self.push_error(
                            type_arg.span,
                            "S10",
                            "a Quazi function value cannot be a type argument inside a C function pointer type or a C flexible array member".to_string(),
                        );
                    }
                }
                // For lazy import tracking: record the object chain path (not the method itself)
                if let Some((base, path)) = Self::extract_field_chain(object)
                    && let Some(sym) = self.resolve_for_read(&base)
                    && sym.is_import
                {
                    let import_base = sym.import_path.as_deref().unwrap_or(&base);
                    let full_access = if path.is_empty() {
                        import_base.to_string()
                    } else {
                        format!("{}.{}", import_base, path.join("."))
                    };
                    self.lazy_import_accesses
                        .entry(base)
                        .or_default()
                        .insert(full_access);
                }
                if self.is_module_import_receiver(object) {
                    let module_method = self.resolve_module_method(object, method);
                    let contextual_signature = module_method.as_ref().and_then(|resolved| {
                        // A generic type's function (`util.Bag.of(None)`) has its
                        // impl's parameters open too: they leaked into the
                        // arguments (`Option[K]` of the callee's `K`: C20fl review 3).
                        let all_params = self.generic_params_for_function(resolved);
                        self.resolve_symbol(resolved).map(|symbol| {
                            let mut substitution: std::collections::HashMap<String, TypeKind> =
                                explicitly_named_params(&all_params, &symbol.generic_params, type_args.len())
                                    .unwrap_or_default()
                                    .iter()
                                    .zip(type_args.iter())
                                    .map(|(param, arg)| (param.clone(), arg.node.clone()))
                                    .collect();
                            let impl_params = self.bind_declared_result(&symbol, &all_params, &mut substitution);
                            self.bind_open_arguments(&symbol, args, named_args, &impl_params, &mut substitution);
                            let params = symbol
                                .params
                                .iter()
                                .map(|param| contextual_call_parameter(param, &all_params, &substitution))
                                .collect::<Vec<_>>();
                            let names = self
                                .fn_param_names
                                .get(resolved)
                                .cloned()
                                .unwrap_or_default();
                            (params, names)
                        })
                    });
                    self.note_format_template(module_method.as_deref(), args, named_args, false);
                    // Errors of the arguments make the call wrong already.
                    let reported_before_call = self.errors.len();
                    let arg_evals = self.type_check_call_arguments(
                        args,
                        named_args,
                        reachable,
                        contextual_signature
                            .as_ref()
                            .map(|(params, names)| (params.as_slice(), names.as_slice())),
                        module_method.as_deref(),
                    );
                    if let Some(resolved) = &module_method {
                        if let Some(sym) = self.resolve_symbol(resolved) {
                            self.check_module_function_visibility(&sym, method, expr.span);
                            if !matches!(sym.kind, SymbolKind::Function) {
                                let msg = if let Some(ref path) = sym.import_path {
                                    let module_path = path
                                        .rsplit_once('.')
                                        .map(|(prefix, _)| prefix.to_string())
                                        .unwrap_or_else(|| path.clone());
                                    format!("'{}' is not exported by '{}'", method, module_path)
                                } else {
                                    format!("function '{}' does not exist", resolved)
                                };
                                self.push_error(expr.span, "S04", msg);
                                ExprEval::default()
                            } else {
                                let mut sym = self
                                    .resolve_for_read(resolved)
                                    .expect("symbol should resolve");
                                // `module.Type.function(...)` on a generic type infers the
                                // impl's parameters too, and from the declared type, like
                                // the unqualified `Type.function`, unless every type
                                // argument is written. Explicit arguments for the function's
                                // own parameters alone bound the impl's first, so the call
                                // ran a wrongly specialized function (C20fl review 3).
                                let all_params = self.generic_params_for_function(resolved);
                                let own_params = sym.generic_params.clone();
                                // The callee as written (`util.Bag.first`), not the
                                // type's function it resolves to (`Bag.first`).
                                let written = Self::extract_field_chain(object).map_or_else(
                                    || resolved.clone(),
                                    |(base, path)| format!("{}.{method}", std::iter::once(base).chain(path).collect::<Vec<_>>().join(".")),
                                );
                                let impl_function = all_params.len() > own_params.len();
                                if impl_function {
                                    sym.generic_params = all_params.clone();
                                }
                                let mut uninferred = Vec::new();
                                if !named_args.is_empty() {
                                    self.validate_named_args(
                                        expr.span,
                                        resolved,
                                        named_args,
                                        args.len(),
                                    );
                                }
                                let ordered = self.slot_ordered_evals(
                                    resolved,
                                    &sym,
                                    args.len(),
                                    named_args,
                                    &arg_evals,
                                );
                                let mut written_type_args = type_args.as_slice();
                                let inferred = if type_args.is_empty() {
                                    let inferred = impl_function
                                        .then(|| {
                                            let own = Symbol { generic_params: own_params.clone(), ..sym.clone() };
                                            self.declared_call_type_args(&own, &ordered, &all_params, expr.span)
                                        })
                                        .flatten()
                                        .or_else(|| self.infer_call_type_args(&sym, &ordered, expr.span));
                                    if inferred.is_none() {
                                        uninferred = self.uninferred_type_params(resolved, &sym, &ordered);
                                    }
                                    inferred
                                } else if impl_function && type_args.len() != all_params.len() {
                                    written_type_args = &[];
                                    if type_args.len() == own_params.len() {
                                        let mut subst: std::collections::HashMap<String, TypeKind> = own_params
                                            .iter()
                                            .zip(type_args)
                                            .map(|(param, argument)| (param.clone(), self.resolve_type_aliases(&argument.node)))
                                            .collect();
                                        let own = Symbol { generic_params: own_params.clone(), ..sym.clone() };
                                        self.type_args_from_declared_result(&own, &ordered, &all_params, &mut subst);
                                        uninferred = all_params
                                            .iter()
                                            .filter(|param| {
                                                subst
                                                    .get(*param)
                                                    .is_none_or(|ty| type_contains_error(&self.resolve_type_aliases(ty)))
                                            })
                                            .cloned()
                                            .collect();
                                        if uninferred.is_empty() {
                                            Some(
                                                all_params
                                                    .iter()
                                                    .map(|param| Spanned::new(subst[param].clone(), expr.span))
                                                    .collect(),
                                            )
                                        } else {
                                            // The arguments are still checked against the
                                            // function's own parameters.
                                            sym.params = sym.params.iter().map(|param| substitute_type_kind(param, &subst)).collect();
                                            sym.ty = sym.ty.as_ref().map(|ty| substitute_type_kind(ty, &subst));
                                            None
                                        }
                                    } else {
                                        self.report_type_argument_count(&written, &all_params, &own_params, type_args.len(), expr.span);
                                        uninferred = all_params.clone();
                                        None
                                    }
                                } else {
                                    None
                                };
                                let mut eval = self.check_function_call(
                                    resolved,
                                    expr.span,
                                    expr.span,
                                    args,
                                    named_args,
                                    &arg_evals,
                                    &sym,
                                    inferred.as_deref().unwrap_or(written_type_args),
                                );
                                if !uninferred.is_empty() {
                                    let inherited_error = Self::call_arguments(args, named_args)
                                        .zip(&arg_evals)
                                        .any(|(arg, eval)| self.argument_inherits_an_error(arg, eval));
                                    let hint = self.uninferred_type_args_hint(&written, resolved, &uninferred, sym.ty.as_ref());
                                    self.reject_uninferred_type_args(&written, &uninferred, inherited_error, reported_before_call, &hint, expr.span);
                                    eval.ty = eval.ty.as_ref().map(|ty| Self::unbound_result_type(ty, &uninferred));
                                }
                                inferred_type_args =
                                    inferred.map(|args| args.into_iter().map(|arg| arg.node).collect());
                                resolved_method = Some(resolved.clone());
                                eval
                            }
                        } else if !self.source_files.is_empty() {
                            // The receiver is an imported module namespace, but the
                            // qualified name does not resolve to any symbol. When source
                            // files are present (real loader run), emit a clear S04 error
                            // instead of silently producing default code. Raw tests that
                            // do not load imports stay lenient.
                            let message = self.missing_module_member_message(object, method);
                            self.push_error(expr.span, "S04", message);
                            ExprEval::default()
                        } else {
                            ExprEval::default()
                        }
                    } else {
                        ExprEval::default()
                    }
                } else {
                    // Static generic struct namespace call: `Box.new(42)`, `Pair.make(a, b)`.
                    // Object is a struct type name used as namespace, not a value.
                    // Infer concrete type args from actual arg types so the return type
                    // propagates correctly (e.g. `Box.new(42)` → `Box[i32]`).
                    if let ExprKind::Ident(source_name) = &object.node {
                        if self
                            .current_generic_params
                            .iter()
                            .any(|scope| scope.contains(source_name))
                            && !self.resolve_symbol(source_name).is_some_and(|symbol| {
                                matches!(
                                    symbol.kind,
                                    SymbolKind::Variable { .. } | SymbolKind::Parameter
                                )
                            })
                        {
                            // `T.make(args)` with `T: Trait` calls the trait's
                            // receiverless method; each specialization calls the
                            // concrete impl (`P.make`).
                            let param = source_name.clone();
                            let bounds: Vec<String> = self
                                .current_generic_bounds()
                                .into_iter()
                                .filter(|(bounded, _)| *bounded == param)
                                .map(|(_, bound)| bound)
                                .collect();
                            let signature = bounds.iter().find_map(|bound| {
                                self.bound_trait_signatures(bound)
                                    .and_then(|methods| methods.get(method).cloned())
                                    .filter(|signature| signature.associated)
                            });
                            let Some(signature) = signature else {
                                self.push_error(object.span, "S14", format!("`{param}.{method}` needs a bound `{param}: Trait` whose trait declares `@associated fn {method}`"));
                                return ExprEval::default();
                            };
                            let self_type = TypeKind::Named { name: param.clone(), type_args: Vec::new() };
                            let evals: Vec<ExprEval> = args
                                .iter()
                                .map(|argument| self.type_check_part(argument, reachable, None))
                                .collect();
                            if args.len() != signature.params.len() {
                                self.push_error(expr.span, "S08", format!("`{param}.{method}` expects {} argument(s), got {}", signature.params.len(), args.len()));
                            }
                            for ((argument, eval), expected) in args.iter().zip(&evals).zip(&signature.params) {
                                let expected = substitute_self_type(expected, &self_type);
                                if let Some(actual) = &eval.ty
                                    && !self.check_argument_compat(argument, &expected, actual)
                                {
                                    self.push_error(argument.span, "S08", format!("argument of `{param}.{method}`: expected {expected}, got {actual}"));
                                }
                            }
                            if let Some(function) = self.current_function.last().cloned() {
                                self.bound_method_calls
                                    .entry(function)
                                    .or_default()
                                    .push((param.clone(), method.to_string()));
                            }
                            self.associated_trait_calls.insert((expr.span.start, expr.span.end));
                            let result = ExprEval {
                                ty: Some(substitute_self_type(&signature.return_ty, &self_type)),
                                const_value: None,
                            };
                            self.annotate_expr(expr, &result, reachable, None);
                            return result;
                        }
                        let canonical = self.resolve_type_aliases(&TypeKind::Named {
                            name: source_name.clone(),
                            type_args: vec![],
                        });
                        let struct_name = match &canonical {
                            TypeKind::Named { name, .. } => name,
                            _ => source_name,
                        };
                        let method_full = format!("{struct_name}.{method}");
                        let is_enum_method = self.enums.get(struct_name.as_str())
                            .is_some_and(|info| !info.variants.contains_key(method))
                            && self.resolve_symbol(&method_full).is_some();
                        let is_type_namespace = (self.struct_defs.contains_key(struct_name.as_str())
                            || is_enum_method)
                            && !self
                                .current_generic_params
                                .iter()
                                .any(|scope| scope.contains(source_name))
                            && !matches!(
                                self.resolve_symbol(source_name).map(|s| s.kind),
                                Some(SymbolKind::Variable { .. }) | Some(SymbolKind::Parameter)
                            );
                        if is_type_namespace {
                            if let Some(sym) = self.resolve_for_read(&method_full) {
                                // Retain declaration identity independently of whether
                                // this call's generic arguments have been inferred.
                                self.record_source_call_declaration(expr.span, &method_full);
                                let param_names = self
                                    .fn_param_names
                                    .get(&method_full)
                                    .cloned()
                                    .unwrap_or_default();
                                // An argument's own error already rejects the call.
                                let reported_before_call = self.errors.len();
                                let struct_params = self.generic_params_for_function(&method_full);
                                let impl_params =
                                    self.impl_generic_params.get(&method_full).cloned().unwrap_or_default();
                                // Bindings known before the arguments are typed: the
                                // explicit type arguments, then the declared result type
                                // for the impl's parameters. Explicit ones win, and a
                                // declared type that contradicts them is the outer
                                // check's mismatch (it overrode them: C20fl review 3).
                                let mut subst = self.explicit_type_arguments(
                                    &method_full,
                                    &struct_params,
                                    &sym.generic_params,
                                    type_args,
                                    expr.span,
                                );
                                if let (Some(expected), Some(result)) =
                                    (self.contextual_expected_types.last().cloned(), sym.ty.as_ref())
                                {
                                    let expected = self.resolve_type_aliases(&expected);
                                    let result = self.resolve_type_aliases(result);
                                    bind_impl_params_from_result(&result, &expected, &impl_params, &mut subst);
                                }
                                self.bind_open_arguments(&sym, args, named_args, &impl_params, &mut subst);
                                // The arguments see their parameters with those bindings
                                // and no open parameter: against the raw `Option[T]`,
                                // `None` was an `Option[T]` of the callee's own `T`, and
                                // `Some(5)` was rejected (C20fl review 3).
                                let contextual_params: Vec<TypeKind> = sym
                                    .params
                                    .iter()
                                    .map(|param| contextual_call_parameter(param, &struct_params, &subst))
                                    .collect();
                                self.note_format_template(Some(&method_full), args, named_args, false);
                                let all_evals = self.type_check_call_arguments(
                                    args,
                                    named_args,
                                    reachable,
                                    Some((&contextual_params, &param_names)),
                                    Some(&method_full),
                                );
                                let arg_evals = &all_evals[..args.len()];
                                if !named_args.is_empty() {
                                    self.validate_named_args(
                                        expr.span,
                                        &method_full,
                                        named_args,
                                        args.len(),
                                    );
                                }
                                // Named arguments infer through their declared slots.
                                let slot_evals = self.slot_ordered_evals(
                                    &method_full,
                                    &sym,
                                    args.len(),
                                    named_args,
                                    &all_evals,
                                );
                                let mut inferred_static_args = None;
                                let from = self
                                    .current_function
                                    .last()
                                    .cloned()
                                    .unwrap_or_else(|| "__program__".to_string());
                                // Parameter types to check the arguments against; generic
                                // ones only once every type parameter is inferred.
                                let mut checked_params: Option<Vec<TypeKind>> =
                                    struct_params.is_empty().then(|| sym.params.clone());
                                // A concrete call should reach its specialization without
                                // also keeping the declaration's symbolic dependencies live.
                                let mut dependency = method_full.clone();
                                let ret_ty = if !struct_params.is_empty() {
                                    let mut from_arguments = std::collections::HashMap::new();
                                    for (param_ty, arg_eval) in
                                        sym.params.iter().zip(slot_evals.iter())
                                    {
                                        if let Some(arg_ty) = &arg_eval.ty {
                                            self.infer_call_subst(
                                                param_ty,
                                                arg_ty,
                                                &struct_params,
                                                &mut from_arguments,
                                            );
                                        }
                                    }
                                    // For variadic methods, also infer from args beyond the fixed params.
                                    if sym.variadic
                                        && arg_evals.len() > sym.params.len()
                                        && let Some(param_ty) = sym.params.last()
                                    {
                                        for arg_eval in &arg_evals[sym.params.len()..] {
                                            if let Some(arg_ty) = &arg_eval.ty {
                                                self.infer_call_subst(
                                                    param_ty,
                                                    arg_ty,
                                                    &struct_params,
                                                    &mut from_arguments,
                                                );
                                            }
                                        }
                                    }
                                    // A closure argument still sees the callee's open
                                    // parameters (`|a|` of `fn(T) T` is `fn(T) ..`), which
                                    // name no type of the caller. A caller's own parameter
                                    // or a declared type of that name (`Stack.of(Item {..})`
                                    // with `struct Item`) is a real binding: C20fl review 3.
                                    let leaked: Vec<String> = struct_params
                                        .iter()
                                        .filter(|param| {
                                            !self.current_generic_params.iter().any(|scope| scope.contains(*param))
                                                && !self.is_declared_type_name(param)
                                        })
                                        .cloned()
                                        .collect();
                                    for (param, ty) in from_arguments {
                                        if !type_mentions_params(&ty, &leaked) {
                                            subst.entry(param).or_insert(ty);
                                        }
                                    }
                                    // What neither tells (`id(Bag.new()).tagged(4)`)
                                    // comes from the nearest expected type.
                                    self.bind_from_nearest_expected(sym.ty.as_ref(), &impl_params, &mut subst);
                                    // Unbound parameters would call the unspecialized
                                    // function (`S.show(None)` called `main`): C20fl.
                                    let unbound: Vec<String> = struct_params
                                        .iter()
                                        .filter(|param| {
                                            subst
                                                .get(*param)
                                                .is_none_or(|ty| type_contains_error(&self.resolve_type_aliases(ty)))
                                        })
                                        .cloned()
                                        .collect();
                                    let specialized = sym.ty.as_ref().map(|t| substitute_type_kind(t, &subst));
                                    if unbound.is_empty() {
                                        let type_args: Vec<TypeKind> = struct_params
                                            .iter()
                                            .filter_map(|p| subst.get(p).cloned())
                                            .collect();
                                        inferred_static_args = Some(type_args.clone());
                                        self.record_ownership_call_site(
                                            expr.span,
                                            Some((&method_full, &type_args)),
                                        );
                                        let specialized_params: Vec<TypeKind> = sym
                                            .params
                                            .iter()
                                            .map(|param| substitute_type_kind(param, &subst))
                                            .collect();
                                        checked_params = Some(specialized_params.clone());
                                        self.record_fn_value_layout(
                                            &method_full,
                                            &type_args,
                                            &specialized_params,
                                            specialized.as_ref(),
                                            sym.variadic,
                                            expr.span,
                                        );
                                        let mono_name =
                                            mangle_monomorphized(&method_full, &type_args);
                                        if !self.has_monomorphization(
                                            &method_full,
                                            &type_args,
                                            &mono_name,
                                        ) {
                                            self.monomorphizations.push(MonomorphizationInfo {
                                                fn_name: method_full.clone(),
                                                type_args,
                                                mangled_name: mono_name.clone(),
                                            });
                                        }
                                        dependency = mono_name;
                                        specialized
                                    } else {
                                        // A wrong arity is the call's one error (C20fl
                                        // review 3: the S08 replaced it).
                                        if self.check_associated_call_arity(expr.span, &sym, args.len() + named_args.len()) {
                                            let inherited_error = Self::call_arguments(args, named_args)
                                                .zip(&all_evals)
                                                .any(|(arg, eval)| self.argument_inherits_an_error(arg, eval));
                                            let hint = self.uninferred_type_args_hint(
                                                &method_full,
                                                &method_full,
                                                &unbound,
                                                sym.ty.as_ref(),
                                            );
                                            self.reject_uninferred_type_args(
                                                &method_full,
                                                &unbound,
                                                inherited_error,
                                                reported_before_call,
                                                &hint,
                                                expr.span,
                                            );
                                        }
                                        specialized.map(|ty| Self::unbound_result_type(&ty, &unbound))
                                    }
                                } else {
                                    self.record_ownership_call_site(
                                        expr.span,
                                        Some((&method_full, &[])),
                                    );
                                    sym.ty.clone()
                                };
                                self.add_dependency_edge(DependencyKind::Call, &from, &dependency);
                                self.check_private_associated_call(&method_full, expr.span);
                                if let Some(params) = checked_params {
                                    self.check_associated_call_arguments(
                                        expr.span,
                                        &sym,
                                        &params,
                                        args,
                                        arg_evals,
                                        named_args.len(),
                                    );
                                    self.check_associated_named_arguments(
                                        &sym,
                                        &params,
                                        &param_names,
                                        named_args,
                                        &all_evals[args.len()..],
                                    );
                                }
                                let eval = ExprEval {
                                    ty: ret_ty,
                                    const_value: None,
                                };
                                self.annotate_expr(expr, &eval, reachable, None);
                                // Codegen names the specialization from these, in the
                                // function's type-parameter order.
                                if let Some(inferred) = inferred_static_args
                                    && let Some(annotation) = self.annotated_exprs.last_mut()
                                {
                                    annotation.inferred_type_args = inferred;
                                }
                                self.reject_nested_owned_function_expression(expr, &eval);
                                return eval;
                            }

                            for arg in args {
                                self.type_check_expr(arg, reachable);
                            }
                            for (_, arg) in named_args {
                                self.type_check_expr(arg, reachable);
                            }
                            self.push_error(
                                expr.span,
                                "S04",
                                format!(
                                    "associated function `{method_full}` does not exist; define it in an `impl {struct_name}` block"
                                ),
                            );
                            return ExprEval::default();
                        }
                    }

                    // Qualified enum constructor calls (`Option.Some(x)`,
                    // `Shape.Circle(5.0)`) are lowered structurally by codegen
                    // but have no semantic constructor resolution. Validate the
                    // variant, its arity, and the one-slot payload
                    // representation here; associated functions on the enum
                    // type keep their normal resolution below.
                    if let ExprKind::Ident(enum_name) = &object.node
                        && self.enums.contains_key(enum_name.as_str())
                        && matches!(
                            self.resolve_symbol(enum_name).map(|symbol| symbol.kind),
                            Some(SymbolKind::TypeName)
                        )
                    {
                        let variant_arity = self
                            .enums
                            .get(enum_name.as_str())
                            .and_then(|info| info.variants.get(method).copied());
                        let has_associated_fn = self
                            .resolve_symbol(&format!("{enum_name}.{method}"))
                            .is_some();
                        if variant_arity.is_some() || !has_associated_fn {
                            match variant_arity {
                                None => {
                                    self.push_error(
                                        expr.span,
                                        "S04",
                                        format!(
                                            "enum `{enum_name}` has no variant or associated function `{method}`"
                                        ),
                                    );
                                }
                                Some(arity) => {
                                    if arity != args.len() {
                                        self.push_error(
                                            expr.span,
                                            "S08",
                                            format!(
                                                "{enum_name}.{method} expects exactly {arity} argument(s)"
                                            ),
                                        );
                                    }
                                }
                            }
                            let enum_params = self
                                .declared_type_parameters(enum_name)
                                .cloned()
                                .unwrap_or_default();
                            let param = |index: usize| -> Vec<TypeKind> {
                                enum_params
                                    .get(index)
                                    .map(|name| TypeKind::Named {
                                        name: name.clone(),
                                        type_args: Vec::new(),
                                    })
                                    .into_iter()
                                    .collect()
                            };
                            let declared_fields = match (enum_name.as_str(), method.as_str()) {
                                ("Option", "Some") | ("Result", "Ok") => param(0),
                                ("Result", "Err") => param(1),
                                _ => self
                                    .enums
                                    .get(enum_name.as_str())
                                    .and_then(|info| info.variant_fields.get(method))
                                    .cloned()
                                    .unwrap_or_default(),
                            };
                            let mut substitution = std::collections::HashMap::new();
                            if !enum_params.is_empty()
                                && let Some(TypeKind::Named { name: expected_name, type_args }) = self
                                    .contextual_expected_types
                                    .last()
                                    .map(|expected| self.resolve_type_aliases(expected))
                                && expected_name == *enum_name
                                && type_args.len() == enum_params.len()
                            {
                                substitution.extend(known_type_arguments(&enum_params, type_args));
                            }
                            let mut payload_types = Vec::new();
                            for (index, arg) in args.iter().enumerate() {
                                // A field type already known (from the enum or the
                                // expected type) guides the payload, as an argument's
                                // parameter type does (`E.A(Array.new())`).
                                // Only parameters still unknown count: after
                                // substitution `T` may be the function's own.
                                let unknown: Vec<String> = enum_params
                                    .iter()
                                    .filter(|param| !substitution.contains_key(*param))
                                    .cloned()
                                    .collect();
                                let known_field = declared_fields
                                    .get(index)
                                    .filter(|_| variant_arity.is_some())
                                    .filter(|field| !type_mentions_any(field, &unknown))
                                    .map(|field| substitute_type_kind(field, &substitution));
                                let arg_eval = match &known_field {
                                    Some(field) => self.type_check_expr_expected(arg, reachable, Some(field)),
                                    None => self.type_check_part(arg, reachable, None),
                                };
                                if variant_arity.is_none() {
                                    continue;
                                }
                                let Some(payload_ty) = &arg_eval.ty else {
                                    continue;
                                };
                                payload_types.push((index, payload_ty.clone()));
                                if let Some(field_ty) = declared_fields.get(index) {
                                    infer_struct_type_subst(
                                        field_ty,
                                        payload_ty,
                                        &enum_params,
                                        &mut substitution,
                                    );
                                }
                                let resolved = self.resolve_type_aliases(payload_ty);
                                if !matches!(resolved, TypeKind::Error)
                                    && crate::runtime_layout::runtime_value_layout(&resolved)
                                        .slot_count().is_none()
                                {
                                    self.push_error(
                                        arg.span,
                                        "S14",
                                        format!(
                                            "{enum_name}.{method} payload `{resolved}` cannot be stored through the current one-slot enum representation"
                                        ),
                                    );
                                }
                            }
                            if let Some(TypeKind::Named { name: expected_name, type_args }) = self
                                .contextual_expected_types
                                .nearest_if_alone()
                                .map(|expected| self.resolve_type_aliases(expected))
                                && expected_name == *enum_name
                                && type_args.len() == enum_params.len()
                            {
                                for (param, ty) in known_type_arguments(&enum_params, type_args) {
                                    substitution.entry(param).or_insert(ty);
                                }
                            }
                            // Each payload must fit its declared field once the
                            // enum's parameters are known; this also records a
                            // conversion to a `dyn Trait` field.
                            for (index, payload_ty) in payload_types {
                                let Some(field_ty) = declared_fields.get(index) else {
                                    continue;
                                };
                                // `Array.new()` is still `Array[T]` here; its
                                // parameter comes from the field, as for arguments.
                                // Only parameters still unknown count: after
                                // substitution `T` may be the function's own
                                // `T` (`Option.Some(r)` in `fn f[T]`).
                                let unknown: Vec<String> = enum_params
                                    .iter()
                                    .filter(|param| !substitution.contains_key(*param))
                                    .cloned()
                                    .collect();
                                if type_mentions_any(field_ty, &unknown) {
                                    continue;
                                }
                                let field_ty = substitute_type_kind(field_ty, &substitution);
                                if self.mentions_unresolved_type_parameter(&payload_ty) {
                                    // A reference payload (also inside fixed
                                    // arrays) is checked whatever `T` is: `&T` is
                                    // never an `&T!` payload, and `E.A(r)` of
                                    // `r: &T!` for `&T` (or `E.A([r])` for
                                    // `[&T; N]`) loads the view where `T` is `str`
                                    // (C20ey).
                                    let strip_arrays = |mut ty: TypeKind| {
                                        while let TypeKind::Array { elem_ty, .. } = ty {
                                            ty = self.resolve_type_aliases(&elem_ty.node);
                                        }
                                        ty
                                    };
                                    let reference_payload = matches!(
                                        (
                                            strip_arrays(self.resolve_type_aliases(&field_ty)),
                                            strip_arrays(self.resolve_type_aliases(&payload_ty)),
                                        ),
                                        (
                                            TypeKind::Ref { .. } | TypeKind::MutRef { .. },
                                            TypeKind::Ref { .. } | TypeKind::MutRef { .. }
                                        )
                                    );
                                    let _ = reference_payload;
                                    if !self.check_expr_compat(&args[index], &field_ty, &payload_ty)
                                    {
                                        self.push_error(
                                            args[index].span,
                                            "S08",
                                            format!(
                                                "{enum_name}.{method} payload: expected {field_ty}, got {payload_ty}"
                                            ),
                                        );
                                    }
                                    continue;
                                }
                                if !self.check_expr_compat(&args[index], &field_ty, &payload_ty) {
                                    self.push_error(
                                        args[index].span,
                                        "S08",
                                        format!(
                                            "{enum_name}.{method} payload: expected {field_ty}, got {payload_ty}"
                                        ),
                                    );
                                }
                            }
                            // A valid constructor has its enum type once every
                            // type parameter is known (D-021 В10А: its owner
                            // must be destroyed). A user enum whose parameter
                            // neither the payloads nor the expected type give
                            // is S14: untyped, it passed as any type
                            // (`bad(Ei.L(2.5))` of `bad(x: i64)`, plan C20fs).
                            // `Option`/`Result` take the other payload from
                            // their context.
                            let unknown: Vec<String> = enum_params
                                .iter()
                                .filter(|param| !substitution.contains_key(*param))
                                .cloned()
                                .collect();
                            if variant_arity.is_some()
                                && !unknown.is_empty()
                                && !matches!(enum_name.as_str(), "Option" | "Result")
                            {
                                self.push_error(
                                    expr.span,
                                    "S14",
                                    format!(
                                        "cannot infer type argument `{}` of `{enum_name}.{method}` from its payload; declare the value's type (`const v: {enum_name}[..] = ..`)",
                                        unknown.join("`, `")
                                    ),
                                );
                                let eval = ExprEval { ty: Some(TypeKind::Error), ..ExprEval::default() };
                                self.annotate_expr(expr, &eval, reachable, None);
                                return eval;
                            }
                            let eval = if variant_arity.is_some()
                                && enum_params.iter().all(|param| substitution.contains_key(param))
                            {
                                ExprEval {
                                    ty: Some(TypeKind::Named {
                                        name: enum_name.clone(),
                                        type_args: enum_params
                                            .iter()
                                            .map(|param| {
                                                Spanned::new(substitution[param].clone(), expr.span)
                                            })
                                            .collect(),
                                    }),
                                    ..ExprEval::default()
                                }
                            } else if variant_arity.is_some()
                                && matches!(enum_name.as_str(), "Option" | "Result")
                            {
                                // Preserve known payloads and mark the missing
                                // parameter with `<error>` (matching unqualified
                                // `Ok`/`Err`/`Some`), so `bad(Result.Ok(2.5))`
                                // is S08 and unconstrained `Result.Err(..)` is
                                // S14 (plan C20fs, C20fy).
                                ExprEval {
                                    ty: Some(TypeKind::Named {
                                        name: enum_name.clone(),
                                        type_args: enum_params
                                            .iter()
                                            .map(|param| {
                                                Spanned::new(
                                                    substitution
                                                        .get(param)
                                                        .cloned()
                                                        .unwrap_or(TypeKind::Error),
                                                    expr.span,
                                                )
                                            })
                                            .collect(),
                                    }),
                                    ..ExprEval::default()
                                }
                            } else {
                                ExprEval::default()
                            };
                            self.annotate_expr(expr, &eval, reachable, None);
                            self.reject_nested_owned_function_expression(expr, &eval);
                            return eval;
                        }
                    }

                    let receiver_context = self.constructed_receiver(object, method);
                    let object_eval = self.type_check_part(object, reachable, receiver_context);
                    if let Some(span) = self.converted_dyn_arm(object) {
                        self.push_error(
                            span,
                            "S10",
                            "this arm converts a named value to a trait object that nothing would own as a method receiver; bind the whole `match`/`if` to a `const` first".to_string(),
                        );
                    }
                    self.check_array_slice_elements(object_eval.ty.as_ref(), method, expr.span);
                    // Only builtin-style parse[T] falls back to parse_<suffix>.
                    // A declared consuming or legacy parse method has neither
                    // explicit borrow capability, but must still take priority.
                    let has_declared_parse = object_eval.ty.as_ref().is_some_and(|ty| {
                        let resolved = self.resolve_type_aliases(ty);
                        let type_name = super::declare::type_kind_base_name(&resolved);
                        let leaf = type_name.rsplit('.').next().unwrap_or(&type_name);
                        [format!("{type_name}.parse"), format!("{leaf}.parse")]
                            .iter()
                            .any(|name| self.resolve_symbol(name).is_some())
                    });
                    let capability_method = if method == "parse" && !has_declared_parse {
                        type_args
                            .first()
                            .and_then(|ty| parse_method_suffix(&ty.node))
                            .map(|suffix| format!("parse_{suffix}"))
                            .unwrap_or_else(|| method.clone())
                    } else {
                        method.clone()
                    };
                    let (shared_receiver_is_explicit, exclusive_receiver_is_explicit) = object_eval
                        .ty
                        .as_ref()
                        .map(|ty| {
                            self.explicit_method_receiver_capabilities(ty, &capability_method)
                        })
                        .unwrap_or((false, false));
                    self.require_exclusive_receiver(
                        object,
                        object_eval.ty.as_ref(),
                        &capability_method,
                    );
                    let reference_receiver_is_compatible =
                        object_eval.ty.as_ref().is_some_and(|ty| {
                            match self.resolve_type_aliases(ty) {
                                TypeKind::Ref { inner } => {
                                    shared_receiver_is_explicit
                                        || matches!(
                                            self.resolve_type_aliases(&inner.node),
                                            TypeKind::Str
                                        )
                                }
                                TypeKind::MutRef { .. } => {
                                    shared_receiver_is_explicit || exclusive_receiver_is_explicit
                                }
                                // A value holding references (`Array[&T]`) is
                                // an ordinary receiver (D-037).
                                _ => true,
                            }
                        });
                    // A receiver without a type was reported with its error.
                    let reported = matches!(object_eval.ty, None | Some(TypeKind::Error)) && !self.errors.is_empty();
                    let unusable = !reference_receiver_is_compatible
                        || (self.expr_dereferences_shared_reference(object)
                            && !self.receiver_reaches_through_references(
                                object,
                                shared_receiver_is_explicit,
                                exclusive_receiver_is_explicit,
                            ));
                    if unusable && !reported {
                        let message = if object_eval.ty.as_ref().is_some_and(|ty| self.is_nested_trait_object(ty)) {
                            format!(
                                "method `{method}` of a trait object is called through one reference; copy the inner reference out first (`const r = *x;`)"
                            )
                        } else if exclusive_receiver_is_explicit {
                            format!(
                                "method `{method}` takes an exclusive receiver (`&Self!`); call it through `&value!`, not a shared reference"
                            )
                        } else if object_eval
                            .ty
                            .as_ref()
                            .is_some_and(|ty| matches!(self.resolve_type_aliases(ty), TypeKind::MutRef { .. }))
                        {
                            format!(
                                "method `{method}` takes `self` by value, so it cannot be called through a reference; call it on the value itself (it moves), or declare `self: &Self!` to change it in place"
                            )
                        } else {
                            format!(
                                "method `{method}` takes `self` by value, so it cannot be called through a shared reference; declare `self: &Self` for a read-only method"
                            )
                        };
                        self.push_error(object.span, "S07", message);
                    }
                    let contextual_method_signature =
                        object_eval.ty.as_ref().and_then(|object_ty| {
                            let object_ty = &dyn_through_reference(object_ty);
                            if let TypeKind::Dyn { trait_name } = object_ty {
                                return self
                                    .trait_method_signatures
                                    .get(trait_name.as_str())
                                    .and_then(|methods| methods.get(method))
                                    .map(|signature| {
                                        if signature.has_explicit_receiver {
                                            signature.params[1..].to_vec()
                                        } else {
                                            signature.params.clone()
                                        }
                                    });
                            }
                            let resolved_object_ty = self.resolve_type_aliases(object_ty);
                            let type_name =
                                super::declare::type_kind_base_name(&resolved_object_ty);
                            let mangled = format!("{}.{}", type_name, method);
                            let leaf = format!(
                                "{}.{method}",
                                type_name.rsplit('.').next().unwrap_or(&type_name)
                            );
                            let symbol = self
                                .resolve_symbol(&mangled)
                                .or_else(|| self.resolve_symbol(&leaf))?;
                            let mut substitution: std::collections::HashMap<String, TypeKind> =
                                match receiver_named_type_args(&resolved_object_ty).as_slice() {
                                    type_args if !type_args.is_empty() => self
                                        .struct_generic_params
                                        .get(type_name.as_str())
                                        .map(|params| {
                                            params
                                                .iter()
                                                .zip(type_args.iter())
                                                .map(|(param, ty)| (param.clone(), ty.node.clone()))
                                                .collect()
                                        })
                                        .unwrap_or_default(),
                                    _ => std::collections::HashMap::new(),
                                };
                            for (index, binder) in symbol.generic_params.iter().enumerate() {
                                substitution.remove(binder);
                                if let Some(argument) = type_args.get(index) {
                                    substitution.insert(binder.clone(), argument.node.clone());
                                }
                            }
                            let params = symbol
                                .params
                                .iter()
                                .map(|param| {
                                    contextual_call_parameter(
                                        param,
                                        &symbol.generic_params,
                                        &substitution,
                                    )
                                })
                                .collect::<Vec<_>>();
                            Some(params.get(1..).unwrap_or(&[]).to_vec())
                        });
                    let parameter_names = object_eval
                        .ty
                        .as_ref()
                        .and_then(|ty| {
                            let ty = self.resolve_type_aliases(ty);
                            let type_name = super::declare::type_kind_base_name(&ty);
                            let qualified = format!("{type_name}.{method}");
                            let leaf = format!(
                                "{}.{method}",
                                type_name.rsplit('.').next().unwrap_or(&type_name)
                            );
                            self.fn_param_names
                                .get(&qualified)
                                .or_else(|| self.fn_param_names.get(&leaf))
                                .cloned()
                        })
                        .unwrap_or_default();
                    let mut method_callee: Option<String> = None;
                    if let Some(object_ty) = object_eval.ty.as_ref() {
                        let resolved = self.resolve_type_aliases(object_ty);
                        let type_name = super::declare::type_kind_base_name(&resolved);
                        let mangled = format!("{type_name}.{method}");
                        let leaf = format!(
                            "{}.{method}",
                            type_name.rsplit('.').next().unwrap_or(&type_name)
                        );
                        let name = if self.resolve_symbol(&mangled).is_some() { mangled } else { leaf };
                        self.note_format_template(Some(&name), args, named_args, true);
                        method_callee = Some(name);
                    }
                    let all_evals = self.type_check_call_arguments(
                        args,
                        named_args,
                        reachable,
                        contextual_method_signature
                            .as_ref()
                            .map(|params| (params.as_slice(), parameter_names.as_slice())),
                        method_callee.as_deref(),
                    );
                    let arg_evals = all_evals[..args.len()].to_vec();
                    let named_arg_evals: Vec<(String, Expr, ExprEval)> = named_args
                        .iter()
                        .zip(&all_evals[args.len()..])
                        .map(|((name, arg), eval)| (name.clone(), arg.clone(), eval.clone()))
                        .collect();

                    // Library-defined impl methods take priority over compiler builtins.
                    // Primitive types use the same mangled namespace (`str.foo`,
                    // `i64.foo`, and so on) as named types, which keeps their API in
                    // Quazi instead of hardcoding every convenience method here.
                    // Returns Some(return_ty) when an impl method is found and side-effects recorded.
                    let impl_resolved: Option<(Option<TypeKind>, String)> = if let Some(object_ty) =
                        &object_eval.ty.clone()
                    {
                        let resolved_object_ty = self.resolve_type_aliases(object_ty);
                        // These operations are representation-level compiler builtins on
                        // primitive receivers. Prelude Display impls intentionally express
                        // their defaults in terms of them (for example i32.to_str calls
                        // i32.to_string), so resolving that inner call back to the impl
                        // would recurse forever. Named types still get normal impl lookup.
                        let prefer_primitive_builtin = !receiver_is_named_type(&resolved_object_ty)
                            && matches!(
                                method.as_str(),
                                "len" | "as_string" | "as_str" | "as_ptr" | "parse"
                            );
                        if prefer_primitive_builtin {
                            None
                        } else {
                            let type_name =
                                super::declare::type_kind_base_name(&resolved_object_ty);
                            // Explicit `value.method[T](...)` arguments of a generic method.
                            let explicit_method_type_args: Vec<TypeKind> =
                                type_args.iter().map(|arg| arg.node.clone()).collect();
                            let type_args = receiver_named_type_args(&resolved_object_ty);
                            let mangled = format!("{}.{}", type_name, method);
                            // Impl chunks are indexed by their declared type name. An
                            // imported type may carry a module-qualified display name
                            // (`fs.File`) in expression annotations, but its impl body
                            // is still indexed as `File.close`. Keep lookup in the
                            // qualified semantic namespace, then record the canonical
                            // codegen key for reachability and direct dispatch.
                            let declared_type_name =
                                type_name.rsplit('.').next().unwrap_or(type_name.as_str());
                            let codegen_mangled = format!("{}.{}", declared_type_name, method);
                            let resolved_mangled = if self.resolve_symbol(&mangled).is_some() {
                                mangled.clone()
                            } else {
                                codegen_mangled.clone()
                            };
                            if let Some(sym) = self.resolve_for_read(&resolved_mangled) {
                                let from = self
                                    .current_function
                                    .last()
                                    .cloned()
                                    .unwrap_or_else(|| "__program__".to_string());
                                let impl_params = self
                                    .impl_generic_params
                                    .get(&resolved_mangled)
                                    .cloned()
                                    .unwrap_or_default();
                                let mut subst = std::collections::HashMap::new();
                                let receiver_value_ty = match &resolved_object_ty {
                                    TypeKind::Ref { inner } | TypeKind::MutRef { inner } => {
                                        &inner.node
                                    }
                                    other => other,
                                };
                                if let Some(receiver_ty) = sym.params.first() {
                                    let expected_receiver = match receiver_ty {
                                        TypeKind::Ref { inner } | TypeKind::MutRef { inner } => {
                                            &inner.node
                                        }
                                        other => other,
                                    };
                                    // `rrq.plain()` of `rrq: &&Q[i32]` reaches the
                                    // value through every level (plan C20ha).
                                    let mut receiver_value_ty = receiver_value_ty;
                                    while let TypeKind::Ref { inner } | TypeKind::MutRef { inner } = receiver_value_ty
                                        && match expected_receiver {
                                            TypeKind::Named { name, .. } => !impl_params.contains(name),
                                            other => Self::is_integer(other) || Self::is_float(other) || matches!(other, TypeKind::Bool),
                                        }
                                    {
                                        receiver_value_ty = &inner.node;
                                    }
                                    infer_type_subst(
                                        expected_receiver,
                                        receiver_value_ty,
                                        &impl_params,
                                        &mut subst,
                                    );
                                    let expected_receiver = self.resolve_type_aliases(
                                        &substitute_type_kind(expected_receiver, &subst),
                                    );
                                    if !self.types_compatible(&expected_receiver, receiver_value_ty)
                                    {
                                        self.push_error(
                                            expr.span,
                                            "S08",
                                            format!(
                                                "receiver `{receiver_value_ty}` does not match implementation target `{expected_receiver}`"
                                            ),
                                        );
                                        return ExprEval::default();
                                    }
                                }
                                // A generic method's own parameters come from explicit
                                // type arguments or from its arguments.
                                let method_generics = sym.generic_params.clone();
                                if !method_generics.is_empty() {
                                    if !explicit_method_type_args.is_empty() {
                                        if explicit_method_type_args.len() != method_generics.len() {
                                            self.push_error(
                                                expr.span,
                                                "S08",
                                                format!(
                                                    "method `{codegen_mangled}` takes {} type argument(s), got {}",
                                                    method_generics.len(),
                                                    explicit_method_type_args.len()
                                                ),
                                            );
                                        }
                                        for (param, argument) in
                                            method_generics.iter().zip(&explicit_method_type_args)
                                        {
                                            subst.insert(param.clone(), argument.clone());
                                        }
                                    } else {
                                        for (param, eval) in sym.params.iter().skip(1).zip(arg_evals.iter()) {
                                            if let Some(actual) = &eval.ty {
                                                self.infer_call_subst(param, actual, &method_generics, &mut subst);
                                            }
                                        }
                                        // Named arguments infer through their declared slots.
                                        let names = self
                                            .fn_param_names
                                            .get(&codegen_mangled)
                                            .cloned()
                                            .unwrap_or_default();
                                        for (name, _, eval) in &named_arg_evals {
                                            if let (Some(position), Some(actual)) = (
                                                names
                                                    .iter()
                                                    .position(|parameter| parameter == name),
                                                &eval.ty,
                                            ) && let Some(param) = sym.params.get(position + 1)
                                            {
                                                self.infer_call_subst(
                                                    param,
                                                    actual,
                                                    &method_generics,
                                                    &mut subst,
                                                );
                                            }
                                        }
                                    }
                                    if let Some(missing) =
                                        method_generics.iter().find(|param| !subst.contains_key(*param))
                                    {
                                        self.push_error(
                                            expr.span,
                                            "S14",
                                            format!(
                                                "cannot infer type parameter `{missing}` of `{codegen_mangled}`; write `.{method}[Type](...)`"
                                            ),
                                        );
                                    }
                                }
                                let ownership_type_args = impl_params
                                    .iter()
                                    .chain(&method_generics)
                                    .filter_map(|param| subst.get(param).cloned())
                                    .collect::<Vec<_>>();
                                self.record_ownership_call_site(
                                    expr.span,
                                    Some((&resolved_mangled, &ownership_type_args)),
                                );
                                let substituted_params: Vec<TypeKind> = sym
                                    .params
                                    .iter()
                                    .map(|p| substitute_type_kind(p, &subst))
                                    .collect();
                                let method_params = substituted_params.get(1..).unwrap_or(&[]);
                                let positional_count = arg_evals.len();
                                let total_arg_count = positional_count + named_arg_evals.len();
                                let is_variadic = sym.variadic;
                                let fixed_count = if is_variadic {
                                    method_params.len().saturating_sub(1)
                                } else {
                                    method_params.len()
                                };
                                if !is_variadic && total_arg_count != method_params.len() {
                                    self.push_error(
                                        expr.span,
                                        "S08",
                                        format!(
                                            "expected {} args, got {}",
                                            method_params.len(),
                                            total_arg_count
                                        ),
                                    );
                                } else if is_variadic && total_arg_count < fixed_count {
                                    self.push_error(
                                        expr.span,
                                        "S08",
                                        format!(
                                            "expected at least {} args, got {}",
                                            fixed_count, total_arg_count
                                        ),
                                    );
                                }
                                for (i, arg_eval) in arg_evals.iter().enumerate() {
                                    if is_variadic
                                        && i >= fixed_count
                                        && sym
                                            .attributes
                                            .iter()
                                            .any(|attribute| attribute == "str_variadic")
                                    {
                                        if let Some(argument) = args.get(i) {
                                            self.check_display_argument(arg_eval.ty.as_ref(), argument.span);
                                        }
                                        continue;
                                    }
                                    let param_ty = if is_variadic && i >= fixed_count {
                                        method_params.last()
                                    } else {
                                        method_params.get(i)
                                    };
                                    if let (Some(param_ty), Some(arg_ty)) = (param_ty, &arg_eval.ty)
                                    {
                                        let arg_expr = args.get(i).unwrap_or(expr);
                                        self.complete_sum_argument(arg_expr, arg_ty, param_ty);
                                        if !self.check_argument_compat(arg_expr, param_ty, arg_ty) {
                                            self.push_error(
                                                self.written_argument_span(arg_expr),
                                                "S08",
                                                format!(
                                                    "arg {}: expected {}, got {}{}",
                                                    i + 1,
                                                    param_ty,
                                                    arg_ty,
                                                    self.dyn_impl_target_note(param_ty, arg_ty)
                                                ),
                                            );
                                        }
                                    }
                                }
                                if !named_arg_evals.is_empty() {
                                    let param_names = self
                                        .fn_param_names
                                        .get(&codegen_mangled)
                                        .cloned()
                                        .unwrap_or_default();
                                    let mut seen: std::collections::HashSet<String> =
                                        std::collections::HashSet::new();
                                    for (arg_name, arg_expr, arg_eval) in &named_arg_evals {
                                        if !seen.insert(arg_name.clone()) {
                                            self.push_error(
                                                expr.span,
                                                "S09",
                                                format!("duplicate named argument `{}`", arg_name),
                                            );
                                            continue;
                                        }
                                        let Some(pos) =
                                            param_names.iter().position(|p| p == arg_name)
                                        else {
                                            self.push_error(
                                                expr.span,
                                                "S09",
                                                format!(
                                                    "unknown parameter name `{}` for method `{}`",
                                                    arg_name, codegen_mangled
                                                ),
                                            );
                                            continue;
                                        };
                                        if pos < positional_count {
                                            self.push_error(
                                            expr.span,
                                            "S09",
                                            format!(
                                                "named argument `{}` conflicts with positional argument at position {}",
                                                arg_name,
                                                pos + 1
                                            ),
                                        );
                                            continue;
                                        }
                                        if let (Some(param_ty), Some(arg_ty)) =
                                            (method_params.get(pos), &arg_eval.ty)
                                        {
                                            if !self.check_argument_compat(arg_expr, param_ty, arg_ty) {
                                                self.push_error(
                                                    expr.span,
                                                    "S09",
                                                    format!(
                                                        "named argument `{}`: expected {}, got {}",
                                                        arg_name, param_ty, arg_ty
                                                    ),
                                                );
                                            }
                                        }
                                    }
                                }
                                let module_symbol = sym.clone();
                                self.reject_unsupported_spread(Some(&module_symbol), true, args, named_args);
                                // Apply type substitution to the result and validate the
                                // physical ABI before recording a specialization.
                                let generic_call = !type_args.is_empty() || !method_generics.is_empty();
                                let ret_ty = if generic_call {
                                    sym.ty.as_ref().map(|ty| substitute_type_kind(ty, &subst))
                                } else {
                                    sym.ty.clone()
                                };
                                let mut resolved_target = codegen_mangled.clone();
                                if generic_call {
                                    // Receiver type arguments, then the method's own.
                                    let mut type_kinds: Vec<TypeKind> =
                                        type_args.iter().map(|t| t.node.clone()).collect();
                                    type_kinds.extend(
                                        method_generics
                                            .iter()
                                            .filter_map(|param| subst.get(param).cloned()),
                                    );
                                    self.record_fn_value_layout(
                                        &codegen_mangled,
                                        &type_kinds,
                                        &substituted_params,
                                        ret_ty.as_ref(),
                                        is_variadic,
                                        expr.span,
                                    );
                                    let type_kinds_for_codegen = type_kinds.clone();
                                    let mono_name =
                                        mangle_monomorphized(&codegen_mangled, &type_kinds);
                                    if !self.has_monomorphization(
                                        &codegen_mangled,
                                        &type_kinds,
                                        &mono_name,
                                    ) {
                                        self.monomorphizations.push(MonomorphizationInfo {
                                            fn_name: codegen_mangled.clone(),
                                            type_args: type_kinds,
                                            mangled_name: mono_name.clone(),
                                        });
                                    }
                                    self.add_dependency_edge(
                                        DependencyKind::Call,
                                        &from,
                                        &mono_name,
                                    );
                                    if !method_generics.is_empty() {
                                        resolved_target = mono_name.clone();
                                        // Inside a generic body these name its
                                        // parameters; each specialization of the
                                        // caller substitutes its own.
                                        inferred_type_args = Some(type_kinds_for_codegen.clone());
                                    }
                                } else {
                                    self.add_dependency_edge(
                                        DependencyKind::Call,
                                        &from,
                                        &codegen_mangled,
                                    );
                                }
                                if sym
                                    .attributes
                                    .iter()
                                    .any(|attribute| attribute == "str_variadic")
                                {
                                    self.add_dependency_edge(
                                        DependencyKind::Call,
                                        &from,
                                        "fmt.format",
                                    );
                                    // `self`, the template and the fixed
                                    // parameters come before the tail.
                                    // A method without a template (`fn cnt(self: &L,
                                    // ...xs: Display)`) formats nothing.
                                    let fixed = sym.params.len().saturating_sub(2);
                                    if has_template_parameter(&sym)
                                        && let Some(expanded) = crate::parser::format::expand_format_call_args(
                                            &crate::parser::format::format_template_and_values(args, fixed),
                                        )
                                    {
                                        self.check_format_specs(&expanded);
                                    }
                                }
                                if sym.unsafe_fn && self.unsafe_depth == 0 {
                                    self.push_error(
                                        expr.span,
                                        "S11",
                                        format!(
                                            "call to unsafe method `{}.{}` requires unsafe block or unsafe fn context",
                                            type_name, method
                                        ),
                                    );
                                }
                                Some((ret_ty, resolved_target))
                            } else {
                                None
                            }
                        }
                    } else {
                        None
                    };

                    // Dynamic dispatch retains the declaration's concrete signature.
                    // Methods mentioning `Self` in their return type are not object-safe:
                    // the erased receiver cannot determine a concrete result layout.
                    let dyn_resolved: Option<Option<TypeKind>> = if impl_resolved.is_none() {
                        if let Some(TypeKind::Dyn { trait_name }) =
                            &object_eval.ty.as_ref().map(dyn_through_reference)
                        {
                            let signature = self
                                .trait_method_signatures
                                .get(trait_name.as_str())
                                .and_then(|methods| methods.get(method))
                                .cloned();
                            if let Some(signature) = signature {
                                self.record_dynamic_call_site(expr.span, trait_name, method);
                                let trait_is_generic = self
                                    .resolve_symbol(trait_name)
                                    .is_some_and(|symbol| !symbol.generic_params.is_empty());
                                let method_params = if signature.has_explicit_receiver {
                                    &signature.params[1..]
                                } else {
                                    &signature.params[..]
                                };
                                let object_unsafe_reason = if trait_is_generic {
                                    Some("the trait has unresolved generic parameters")
                                } else if !signature.generic_params.is_empty() {
                                    Some("the method is generic")
                                } else if method_params.iter().any(type_contains_self) {
                                    Some("a non-receiver parameter contains `Self`")
                                } else if type_contains_self(&signature.return_ty) {
                                    Some("the return type contains `Self`")
                                } else {
                                    None
                                };
                                if let Some(reason) = object_unsafe_reason {
                                    self.push_error(
                                        expr.span,
                                        "S14",
                                        format!(
                                            "dynamic call to `{}.{}` is not object-safe because {}",
                                            trait_name, method, reason
                                        ),
                                    );
                                    Some(None)
                                } else {
                                    if !type_args.is_empty() {
                                        self.push_error(
                                            expr.span,
                                            "S14",
                                            "dynamic trait methods do not accept explicit type arguments"
                                                .to_string(),
                                        );
                                    }
                                    if !named_args.is_empty() {
                                        self.push_error(
                                            expr.span,
                                            "S09",
                                            "named arguments are not supported for dynamic trait methods"
                                                .to_string(),
                                        );
                                    }
                                    if args.len() != method_params.len() {
                                        self.push_error(
                                            expr.span,
                                            "S08",
                                            format!(
                                                "expected {} args, got {}",
                                                method_params.len(),
                                                args.len()
                                            ),
                                        );
                                    }
                                    for (index, ((arg, eval), expected)) in args
                                        .iter()
                                        .zip(arg_evals.iter())
                                        .zip(method_params.iter())
                                        .enumerate()
                                    {
                                        if let Some(actual) = &eval.ty
                                            && !self.check_argument_compat(arg, expected, actual)
                                        {
                                            self.push_error(
                                                self.written_argument_span(arg),
                                                "S08",
                                                format!(
                                                    "arg {}: expected {}, got {}{}",
                                                    index + 1,
                                                    expected,
                                                    actual,
                                                    self.dyn_impl_target_note(expected, actual)
                                                ),
                                            );
                                        }
                                    }
                                    Some(Some(signature.return_ty))
                                }
                            } else if self.trait_method_slots.contains_key(trait_name.as_str()) {
                                self.push_error(
                                    expr.span,
                                    "S04",
                                    format!("trait `{}` has no method `{}`", trait_name, method),
                                );
                                Some(None)
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    } else {
                        None
                    };

                    let (ty, resolved_impl_method) = if let Some((impl_ty, resolved_method)) =
                        impl_resolved
                    {
                        (impl_ty, Some(resolved_method))
                    } else if let Some(dyn_ty) = dyn_resolved {
                        (dyn_ty, None)
                    } else {
                        let ref_str = TypeKind::Ref {
                            inner: Box::new(Spanned::new(TypeKind::Str, expr.span)),
                        };
                        let builtin_ty = match method.as_str() {
                            // Built in only for text, arrays, slices and
                            // bytes; a struct without its own `len` falls
                            // through to "no method" (`Box[String].len()`
                            // reached code generation, plan C20bo).
                            "len" if self.may_have_builtin_len(object_eval.ty.as_ref()) => Some(TypeKind::Usize),
                            // D-046: `a.view(i, j)` of a local fixed array or
                            // a `[T]` slice is a `[T]` of the same elements.
                            "view" if self.window_element(object_eval.ty.as_ref()).is_some() => {
                                self.fixed_or_slice_window(object, object_eval.ty.as_ref(), &arg_evals, expr.span)
                            }
                            // A bounded `x: T` calls its bound's method.
                            "to_string" if !self.is_generic_receiver(object_eval.ty.as_ref()) => {
                                self.push_error(expr.span, "S04", "to_string() requires an owned Display implementation; enable the prelude or provide one".to_string());
                                None
                            }
                            "as_string" | "as_str" => match &object_eval.ty {
                                Some(t) if is_string_view_type(&self.resolve_type_aliases(t)) => {
                                    Some(ref_str.clone())
                                }
                                Some(other) => {
                                    self.push_error(
                                        expr.span,
                                        "S06",
                                        format!("as_str() not valid for {} — use to_string() to convert numbers and bools to text", other),
                                    );
                                    None
                                }
                                None => None,
                            },
                            "as_ptr" => match &object_eval.ty {
                                Some(TypeKind::Bytes) => Some(TypeKind::RawPtr {
                                    inner: Box::new(Spanned::new(TypeKind::Uint8, expr.span)),
                                    exclusive: false,
                                }),
                                Some(other) => {
                                    self.push_error(
                                        expr.span,
                                        "S06",
                                        format!("as_ptr() is not available on {}", other),
                                    );
                                    None
                                }
                                None => None,
                            },
                            "parse" => self.resolve_checked_parse(
                                expr.span,
                                &object_eval.ty,
                                type_args,
                                args.len(),
                            ),
                            // Built in for floats only. The prelude declares
                            // them for some integer types: `u8.max` is
                            // reported below (plan C20kj).
                            "abs" | "min" | "max"
                                if object_eval
                                    .ty
                                    .as_ref()
                                    .is_some_and(|ty| Self::is_float(&self.resolve_type_aliases(ty))) =>
                            {
                                object_eval.ty.clone()
                            }
                            "concat"
                                if object_eval
                                    .ty
                                    .as_ref()
                                    .is_some_and(|ty| is_string_view_type(&self.resolve_type_aliases(ty))) =>
                            {
                                Some(ref_str.clone())
                            }
                            _ if let Some(bounded) = self.bounded_generic_method(
                                object_eval.ty.as_ref(),
                                method,
                                expr.span,
                            ) =>
                            {
                                if named_arg_evals.is_empty() {
                                    self.check_bound_call_arguments(
                                        object_eval.ty.as_ref(),
                                        method,
                                        args,
                                        &arg_evals,
                                        expr.span,
                                        false,
                                    );
                                } else {
                                    // Implementations may name their parameters
                                    // differently, as behind `dyn` (plan C20ex).
                                    self.push_error(
                                        expr.span,
                                        "S09",
                                        "named arguments are not supported for calls through a trait bound".to_string(),
                                    );
                                }
                                bounded
                            }
                            _ => {
                                // A struct or scalar receiver with no such method
                                // anywhere: report it instead of an unknown result.
                                let receiver = object_eval.ty.as_ref().map(|ty| {
                                    match self.resolve_type_aliases(ty) {
                                        TypeKind::Ref { inner } | TypeKind::MutRef { inner } => {
                                            self.resolve_type_aliases(&inner.node)
                                        }
                                        other => other,
                                    }
                                });
                                let concrete = match &receiver {
                                    // An enum too (`o.take()` of an `Option`
                                    // reached code generation as a missing
                                    // specialization).
                                    Some(TypeKind::Named { name, .. }) => {
                                        (self.struct_defs.contains_key(name) || self.enums.contains_key(name))
                                            && !self
                                                .current_generic_params
                                                .iter()
                                                .any(|scope| scope.contains(name))
                                    }
                                    Some(ty) => {
                                        Self::is_integer(ty)
                                            || Self::is_float(ty)
                                            || matches!(
                                                ty,
                                                TypeKind::Bool
                                                    | TypeKind::Void
                                                    | TypeKind::Str
                                                    | TypeKind::Slice { .. }
                                                    | TypeKind::Array { .. }
                                                    | TypeKind::Bytes
                                                    | TypeKind::Fn { .. }
                                            )
                                    }
                                    None => false,
                                };
                                // D-043 stage B2: a local fixed array or a
                                // `[T]` slice copies through the prelude
                                // `__slice_copy[E]` (codegen passes the slice).
                                let sliced = if method == "__view" {
                                    self.fixed_or_slice_view(object, object_eval.ty.as_ref(), expr.span)
                                } else {
                                    None
                                };
                                // Range slicing exists only for text (D-034);
                                // `a[i:j]` of an array reached code generation
                                // and failed there (plan item 25).
                                let unsliceable = sliced.is_none() && method == "__view"
                                    && matches!(
                                        receiver,
                                        Some(
                                            TypeKind::Array { .. }
                                                | TypeKind::Slice { .. }
                                                | TypeKind::FlexibleArray { .. }
                                                | TypeKind::Named { .. }
                                        )
                                    );
                                // A step on an array was reported by
                                // `check_array_slice_elements`.
                                let array_step = method == "__slice"
                                    && matches!(&receiver, Some(TypeKind::Array { .. } | TypeKind::Slice { .. }))
                                    || method == "__slice"
                                        && matches!(&receiver, Some(TypeKind::Named { name, .. }) if name == "Array");
                                if (concrete || unsliceable) && sliced.is_none() && !array_step && let Some(receiver) = &receiver {
                                    let message = if method == "__view" {
                                        format!("`{receiver}` cannot be sliced{}", self.prelude_hint(receiver))
                                    } else {
                                        format!("no method `{method}` on type `{receiver}`{}", self.prelude_hint(receiver))
                                    };
                                    self.push_error(expr.span, "S04", message);
                                }
                                sliced
                            }
                        };
                        (builtin_ty, None)
                    };
                    resolved_method = resolved_impl_method;
                    ExprEval {
                        ty,
                        const_value: None,
                    }
                }
            }
            ExprKind::Field { object, name } => {
                // For lazy import tracking: record the full chain including this field
                if let Some((base, mut path)) = Self::extract_field_chain(object)
                    && let Some(sym) = self.resolve_for_read(&base)
                    && sym.is_import
                {
                    path.push(name.clone());
                    let import_base = sym.import_path.as_deref().unwrap_or(&base);
                    let full_access = if path.is_empty() {
                        import_base.to_string()
                    } else {
                        format!("{}.{}", import_base, path.join("."))
                    };
                    self.lazy_import_accesses
                        .entry(base)
                        .or_default()
                        .insert(full_access);
                }
                // Module namespace field referencing a function: `bar.foo` as a value.
                if self.is_module_import_receiver(object) {
                    if let Some(resolved) = self.resolve_module_method(object, name) {
                        if let Some(sym) = self.resolve_for_read(&resolved)
                            && sym.attributes.iter().any(|a| a == "module_const")
                        {
                            if !sym.public {
                                self.push_error(
                                    expr.span,
                                    "S04",
                                    format!("const `{name}` is private to its module"),
                                );
                            }
                            let eval = ExprEval {
                                ty: sym.ty,
                                const_value: sym.const_value,
                            };
                            self.annotate_expr(expr, &eval, reachable, None);
                            // The constant's declaration: navigation, and the
                            // value of a compile-time-evaluated constant (D-032).
                            let binding = self.resolved_binding_for_name(&resolved);
                            if let Some(annotation) = self.annotated_exprs.last_mut() {
                                annotation.resolved_binding = binding;
                            }
                            return eval;
                        }
                        if let Some(sym) = self.resolve_for_read(&resolved) {
                            self.check_module_function_visibility(&sym, name, expr.span);
                            if matches!(sym.kind, SymbolKind::Function) {
                                let return_ty = sym.ty.clone().unwrap_or(TypeKind::Void);
                                let param_types: Vec<Type> = sym
                                    .params
                                    .iter()
                                    .map(|p| Spanned::new(p.clone(), expr.span))
                                    .collect();
                                let from = self
                                    .current_function
                                    .last()
                                    .cloned()
                                    .unwrap_or_else(|| "__program__".to_string());
                                self.add_dependency_edge(DependencyKind::Call, &from, &resolved);
                                let eval = ExprEval {
                                    ty: Some(TypeKind::Fn {
                                        params: param_types,
                                        return_ty: Box::new(Spanned::new(return_ty, expr.span)),
                                    }),
                                    const_value: None,
                                };
                                self.annotate_expr(expr, &eval, reachable, Some(resolved));
                                self.reject_nested_owned_function_expression(expr, &eval);
                                return eval;
                            }
                            // Code generation knows an imported global by its
                            // own name only.
                            if matches!(sym.kind, SymbolKind::Variable { .. }) {
                                self.push_error(
                                    expr.span,
                                    "S04",
                                    format!(
                                        "the global `{name}` cannot be used through its module; import it by name (`import {resolved};`)"
                                    ),
                                );
                                return ExprEval::default();
                            }
                        } else if !self.source_files.is_empty() {
                            let message = self.missing_module_member_message(object, name);
                            self.push_error(expr.span, "S04", message);
                            return ExprEval::default();
                        }
                    }
                }

                let obj_eval = self.type_check_part(object, reachable, None);
                // Every reference level is dereferenced (`rr.x` of `rr: &RW`
                // with `type RW = &W`, plan C20eq).
                let aggregate_ty = obj_eval.ty.as_ref().map(|ty| {
                    let mut resolved = self.resolve_type_aliases(ty);
                    while let TypeKind::Ref { inner } | TypeKind::MutRef { inner } = resolved {
                        resolved = self.resolve_type_aliases(&inner.node);
                    }
                    resolved
                });
                if let Some(TypeKind::Named {
                    name: aggregate_name,
                    ..
                }) = aggregate_ty.as_ref()
                    && self.repr_c_unions.contains(aggregate_name)
                    && self.unsafe_depth == 0
                {
                    self.push_error(
                        expr.span,
                        "S11",
                        format!("reading union field `{name}` requires unsafe context"),
                    );
                }
                // Resolve field type from struct_defs, substituting generic params when present.
                let owner_ty = aggregate_ty.clone();
                let field_ty = match aggregate_ty {
                    Some(TypeKind::Named {
                        name: struct_name,
                        type_args,
                    }) => {
                        let raw = self
                            .struct_defs
                            .get(&struct_name)
                            .and_then(|fields| fields.iter().find(|(fn_, _)| fn_ == name))
                            .map(|(_, ty)| ty.clone());
                        if let Some(raw_ty) = raw {
                            let gp = self
                                .struct_generic_params
                                .get(&struct_name)
                                .cloned()
                                .unwrap_or_default();
                            if !gp.is_empty() && !type_args.is_empty() {
                                let subst: std::collections::HashMap<String, TypeKind> = gp
                                    .iter()
                                    .zip(type_args.iter())
                                    .map(|(p, a)| (p.clone(), a.node.clone()))
                                    .collect();
                                Some(substitute_type_kind(&raw_ty, &subst))
                            } else {
                                Some(raw_ty)
                            }
                        } else {
                            None
                        }
                    }
                    _ => None,
                };
                // `C.B` names a unit variant of a non-generic enum: its type
                // is the enum (`const c = C.B;` must not be untyped, or match
                // exhaustiveness and assignment checks are skipped).
                let field_ty = field_ty.or_else(|| self.unit_variant_type(object, name));
                let field_ty = match field_ty {
                    Some(ty) => Some(ty),
                    None => self.generic_unit_variant_type(object, name, expr.span),
                };
                // A field the value does not have was typed unknown: an
                // assignment to it wrote through the value (`n.a = 5` of an
                // `i64` stored at address 3: plan C20iw).
                if field_ty.is_none()
                    // `St.mk` names a function of the type, which has its
                    // own message.
                    && !matches!(&object.node, ExprKind::Ident(base)
                        if !self.is_local_binding(base)
                            && self.resolve_symbol(&format!("{base}.{name}")).is_some())
                    && let Some(owner) = owner_ty.filter(|owner| {
                        // A raw pointer has its own message.
                        !matches!(owner, TypeKind::Error | TypeKind::RawPtr { .. })
                    })
                {
                    self.push_error(expr.span, "S04", format!("no field `{name}` on type `{owner}`"));
                }
                // A `&T!` field reached through a shared reference (`m.r` with
                // `m: &M`, `self.r` with `self: &Self`) is shared: writing
                // through it would mutate what a shared borrow froze (plan
                // C20dg: `x.grow()` with `self: &M` grew `s` under a live
                // view).
                // Any shared level of the object's chain counts (`r.r2` of
                // `r: &RW!` with `type RW = &W`, C20eq review).
                let field_ty = match field_ty {
                    Some(TypeKind::MutRef { inner })
                        if !self.is_str_pointee(&inner.node)
                            && obj_eval.ty.as_ref().is_some_and(|ty| self.reference_chain_has_shared_level(ty))
                            || self.place_reached_through_shared_reference(object) =>
                    {
                        shared_exclusive_read = self.pointee_may_be_str_view(&inner.node);
                        Some(TypeKind::Ref { inner })
                    }
                    other => other,
                };
                ExprEval {
                    ty: field_ty,
                    const_value: None,
                }
            }
            ExprKind::StructInit { name, fields } => {
                let canonical = self
                    .type_name_bindings
                    .get(name)
                    .map(|binding| binding.name.clone())
                    .unwrap_or_else(|| name.clone());
                let written = &canonical;
                // An alias of a struct names it, with the type arguments that
                // the alias gives (`type IntPair = Pair[i64]`).
                let takes_arguments =
                    self.type_aliases.get(written).is_some_and(|(parameters, _)| !parameters.is_empty());
                let literal_type = if takes_arguments {
                    TypeKind::Error
                } else {
                    self.resolve_type_aliases(&TypeKind::Named { name: written.clone(), type_args: Vec::new() })
                };
                let (target, alias_arguments) = match &literal_type {
                    TypeKind::Named { name, type_args } if self.struct_defs.contains_key(name) => {
                        (name.clone(), type_args.clone())
                    }
                    _ => (written.clone(), Vec::new()),
                };
                let name = &target;
                if self
                    .resolve_symbol(name)
                    .is_some_and(|symbol| symbol.attributes.iter().any(|attr| attr == "opaque"))
                {
                    self.push_error(
                        expr.span,
                        "S14",
                        format!("opaque FFI type `{name}` cannot be constructed in Quazi"),
                    );
                }
                // The runtime String owns its text; a literal outside its
                // declaring file could wrap a borrowed view (`String { data: v
                // }`) and free it later. Its constructors copy instead.
                if let Some(abi) = &self.checked_string_abi
                    && (abi.declaration.name == *name || abi.matches_type(&literal_type))
                    && !self.same_source_file(abi.declaration.span, expr.span)
                {
                    self.push_error(
                        expr.span,
                        "S14",
                        format!(
                            "`{name}` cannot be built with a struct literal outside its declaration; use `{name}.new()` or `{name}.from(text)`"
                        ),
                    );
                }
                if self.repr_c_unions.contains(name) && fields.len() != 1 {
                    self.push_error(
                        expr.span,
                        "S14",
                        format!("union `{name}` construction must initialize exactly one field"),
                    );
                }
                if self.flexible_array_structs.contains(name) {
                    self.push_error(
                        expr.span,
                        "S14",
                        format!(
                            "aggregate `{name}` has a flexible array member and cannot be constructed by value"
                        ),
                    );
                }
                let mut provided = std::collections::HashSet::new();
                for (field, value) in fields {
                    if !provided.insert(field) {
                        self.push_error(
                            value.span,
                            "S07",
                            format!("duplicate field `{field}` in `{name}` initializer"),
                        );
                    }
                }
                let generic_params = self
                    .struct_generic_params
                    .get(name)
                    .cloned()
                    .unwrap_or_default();
                let mut substitution = std::collections::HashMap::new();
                // `const h: Holder[i64] = Holder { item: 5 }` takes its type
                // arguments from the declared type before field inference.
                if !generic_params.is_empty() && alias_arguments.len() == generic_params.len() {
                    substitution.extend(known_type_arguments(&generic_params, alias_arguments));
                } else if !generic_params.is_empty()
                    && let Some(TypeKind::Named { name: expected_name, type_args }) = self
                                    .contextual_expected_types
                                    .last()
                                    .map(|expected| self.resolve_type_aliases(expected))
                    && expected_name == *name
                    && type_args.len() == generic_params.len()
                {
                    substitution.extend(known_type_arguments(&generic_params, type_args));
                }
                if let Some(field_defs) = self.struct_defs.get(name).cloned() {
                    // `Bag { v: Array.new() }.toi()`: nothing else tells `T`.
                    if substitution.len() < generic_params.len()
                        && let Some(TypeKind::Named { name: expected_name, type_args }) = self
                            .contextual_expected_types
                            .nearest()
                            .map(|expected| self.resolve_type_aliases(expected))
                        && expected_name == *name
                        && type_args.len() == generic_params.len()
                    {
                        let guess = known_type_arguments(&generic_params, type_args).collect();
                        let values: Vec<(&TypeKind, &Expr)> = fields
                            .iter()
                            .filter_map(|(field, value)| {
                                let (_, ty) = field_defs.iter().find(|(declared, _)| declared == field)?;
                                Some((ty, value))
                            })
                            .collect();
                        self.take_open_guesses(&generic_params, &guess, &values, &mut substitution);
                    }
                    // Fields run in written order, like call arguments
                    // (D-049): definite initialization follows them. The type
                    // arguments come from the forms of all values first. Where
                    // these do not tell, a value that leaves its type open
                    // goes last: it reads no variable (`Node { next: None,
                    // val: load() }`).
                    let mut order: Vec<&(String, Expr)> = fields.iter().collect();
                    let inferred: Vec<String> =
                        generic_params.iter().filter(|param| !substitution.contains_key(*param)).cloned().collect();
                    if !inferred.is_empty() {
                        let values: Vec<(&TypeKind, &Expr)> = fields
                            .iter()
                            .filter_map(|(field, value)| Some((&field_defs.iter().find(|(declared, _)| declared == field)?.1, value)))
                            .collect();
                        substitution.extend(self.told_type_arguments(&inferred, &values));
                        if inferred.iter().any(|param| !substitution.contains_key(param)) {
                            order.sort_by_key(|(_, value)| self.type_openness(value));
                        }
                    }
                    let mut checked = Vec::new();
                    for (fname, fval) in order {
                        // A field value sees its own field type as context,
                        // never the enclosing literal's (`Box2 { item: Box2 {..} }`).
                        // Parameters the declared type bound (`ret HashMap { keys:
                        // Array.empty() }` in `HashMap[K, V]`) leave a context.
                        let unbound_params: Vec<String> = generic_params
                            .iter()
                            .filter(|param| !substitution.contains_key(*param))
                            .cloned()
                            .collect();
                        let field_context = field_defs
                            .iter()
                            .find(|(declared, _)| declared == fname)
                            .map(|(_, ty)| substitute_type_kind(ty, &substitution))
                            .filter(|ty| !type_mentions_params(ty, &unbound_params))
                            .unwrap_or(TypeKind::Void);
                        let val_eval = if matches!(field_context, TypeKind::Void) {
                            self.type_check_apart(fval, reachable)
                        } else {
                            self.type_check_expr_expected(fval, reachable, Some(&field_context))
                        };
                        if let Some((_, expected_ty)) =
                            field_defs.iter().find(|(fn_, _)| fn_ == fname)
                        {
                            if let Some(got_ty) = val_eval.ty {
                                infer_struct_type_subst(
                                    expected_ty,
                                    &got_ty,
                                    &generic_params,
                                    &mut substitution,
                                );
                                // `P { b: x, a: y }` of a `u8` and an `i64` is a
                                // `P[i64]`, whichever is written first.
                                if let TypeKind::Named { name: param, type_args } = expected_ty
                                    && type_args.is_empty()
                                    && inferred.contains(param)
                                    && self.type_openness(fval) == 0
                                    && substitution.get(param).is_some_and(|bound| self.number_widens(bound, &got_ty))
                                {
                                    substitution.insert(param.clone(), got_ty.clone());
                                }
                                checked.push((fname, fval, expected_ty.clone(), got_ty));
                            }
                        } else {
                            self.push_error(
                                fval.span,
                                "S07",
                                format!("struct '{}' has no field '{}'", name, fname),
                            );
                        }
                    }
                    for (fname, fval, expected_ty, got_ty) in &checked {
                        let concrete_expected =
                            substitute_type_kind(expected_ty, &substitution);
                        // Generic struct instantiation can produce a
                        // field shape the declaration check could not
                        // see; concrete structs are gated at declaration.
                        if !generic_params.is_empty() {
                            let resolved_expected =
                                self.resolve_type_aliases(&concrete_expected);
                            if !matches!(resolved_expected, TypeKind::Error)
                                && crate::runtime_layout::runtime_value_layout(
                                    &resolved_expected,
                                )
                                .slot_count()
                                .is_none()
                            {
                                self.push_error(
                                    fval.span,
                                    "S14",
                                    format!(
                                        "field '{fname}' cannot store `{resolved_expected}` through the current one-slot aggregate representation"
                                    ),
                                );
                            }
                        }
                        // Field values follow the assignment rules:
                        // literals take the field type, numbers convert
                        // only by lossless widening or `as`.
                        if !self.check_expr_compat(fval, &concrete_expected, got_ty) {
                            self.push_error(
                                fval.span,
                                "S08",
                                format!(
                                    "field '{}': expected {}, got {}{}",
                                    fname,
                                    concrete_expected,
                                    got_ty,
                                    self.dyn_impl_target_note(&concrete_expected, got_ty)
                                ),
                            );
                        }
                    }
                } else {
                    // `En { a: 0 }` of an enum built a block that its `match`
                    // read as a variant (batch 21 review).
                    if !self.errors.iter().any(|error| error.span == expr.span) {
                        let message = if name == "Self" {
                            "a struct literal cannot be written with `Self`; write the name of the struct".to_string()
                        } else if takes_arguments {
                            format!("a struct literal cannot be written with the generic alias `{name}`; write the name of the struct")
                        } else {
                            format!("`{name}` is not a struct, so it has no fields to give")
                        };
                        self.push_error(expr.span, "S04", message);
                    }
                    for (_, fval) in fields {
                        self.type_check_expr(fval, reachable);
                    }
                }
                let missing_fields: Vec<String> = if self.repr_c_unions.contains(name) {
                    Vec::new()
                } else {
                    self.struct_defs
                        .get(name)
                        .into_iter()
                        .flatten()
                        .filter(|(field_name, _)| {
                            !fields.iter().any(|(provided, _)| provided == field_name)
                        })
                        .map(|(field_name, _)| field_name.clone())
                        .collect()
                };
                for field_name in missing_fields {
                    self.push_error(
                        expr.span,
                        "S08",
                        format!("missing field '{}' in struct '{}'", field_name, name),
                    );
                }
                ExprEval {
                    ty: Some(TypeKind::Named {
                        name: name.clone(),
                        type_args: if generic_params.iter().all(|param| {
                            substitution.contains_key(param)
                                || self
                                    .current_generic_params
                                    .iter()
                                    .rev()
                                    .any(|params| params.contains(param))
                        }) {
                            generic_params
                                .iter()
                                .map(|param| {
                                    Spanned::new(
                                        substitution.get(param).cloned().unwrap_or_else(|| {
                                            TypeKind::Named {
                                                name: param.clone(),
                                                type_args: Vec::new(),
                                            }
                                        }),
                                        expr.span,
                                    )
                                })
                                .collect()
                        } else {
                            Vec::new()
                        },
                    }),
                    const_value: None,
                }
            }
            ExprKind::Match { scrutinee, arms } => {
                // A `qo` argument bound before the spawn (`parse_qo`, D-019)
                // is checked against its parameter's type, like an ordinary
                // call's argument, and by the `qo` argument rules on its own
                // value, before the binding would dereference a reference.
                let qo_argument = match arms.as_slice() {
                    [arm] => match &arm.pattern.node {
                        PatternKind::Bind(name) if crate::parser::ast::is_qo_argument_name(name) => {
                            Some((name, self.qo_argument_parameter_type(&arm.expr, name)))
                        }
                        _ => None,
                    },
                    _ => None,
                };
                let qo_parameter = qo_argument.as_ref().map(|(_, parameter)| parameter.clone());
                let key = (scrutinee.span.start, scrutinee.span.end);
                if qo_argument.is_some()
                    && !self.qo_prechecked_arguments.contains_key(&key)
                    && !self.qo_closure_arguments.contains_key(&key)
                {
                    self.prepare_qo_arguments(expr, reachable);
                }
                let scrutinee_eval = if let Some(eval) = self.qo_prechecked_arguments.remove(&key) {
                    eval
                } else if let Some(expected) = self.qo_closure_arguments.remove(&key) {
                    self.type_check_expr_expected(scrutinee, reachable, expected.as_ref())
                } else {
                    match &qo_parameter {
                        Some(Some(QoParameter::Declared(expected) | QoParameter::Generic(expected))) => {
                            self.type_check_expr_expected(scrutinee, reachable, Some(expected))
                        }
                        Some(None) => self.type_check_expr_expected(scrutinee, reachable, None),
                        // The type expected of the `match` is its arms', not
                        // its scrutinee's (plan C20ga: `match Option.Some(r)`
                        // took its payload type from the result).
                        None => {
                            self.type_check_apart(scrutinee, reachable)
                        }
                    }
                };
                if let Some((name, _)) = &qo_argument {
                    self.qo_argument_spans.insert((*name).clone(), scrutinee.span);
                }
                let mut scrutinee_ty = scrutinee_eval
                    .ty
                    .as_ref()
                    .map(|ty| self.resolve_type_aliases(ty));
                // A hidden `qo` argument for a declared parameter is completed
                // by it at once, as an ordinary call's argument is (`None`
                // for an `Option[i64]`).
                if let (Some(Some(QoParameter::Declared(parameter))), Some(ty)) = (&qo_parameter, &scrutinee_ty)
                    && type_contains_error(ty)
                {
                    self.complete_sum_argument(scrutinee, ty, parameter);
                    scrutinee_ty = self.latest_annotation(scrutinee.span).and_then(|annotation| annotation.ty.clone());
                }
                let qo_rejected = match (&qo_parameter, &scrutinee_ty) {
                    (Some(parameter), Some(ty)) => !self.check_qo_argument(scrutinee.span, ty, parameter.as_ref()),
                    _ => false,
                };
                // Enum discriminants are readable through either kind of safe
                // reference. Payload projection remains unavailable: a payload
                // binding would require materializing an aggregate or taking a
                // reference to inline scalar storage, neither of which has a
                // stable ownership/provenance model yet.
                let match_scrutinee_ty = match &scrutinee_ty {
                    Some(TypeKind::Ref { inner }) | Some(TypeKind::MutRef { inner }) => {
                        Some(inner.node.clone())
                    }
                    ty => ty.clone(),
                };
                // A rejected `qo` argument binds an error value: the call that
                // uses it reports nothing more.
                let match_scrutinee_ty = if qo_rejected { Some(TypeKind::Error) } else { match_scrutinee_ty };
                let borrowed_enum_scrutinee = matches!(
                    &scrutinee_ty,
                    Some(TypeKind::Ref { .. } | TypeKind::MutRef { .. })
                ) && match_scrutinee_ty.as_ref().is_some_and(|ty| {
                    let TypeKind::Named { name, .. } = self.resolve_type_aliases(ty) else {
                        return false;
                    };
                    self.enums.contains_key(&name)
                });
                let mut initialization_match =
                    self.initialization_match(match_scrutinee_ty.as_ref(), &scrutinee_eval);
                let mut arm_infos = Vec::new();
                let arm_context = self.match_expected_types.remove(&(expr.span.start, expr.span.end));
                // A type that is still open (`Option[T]` of a call that binds
                // `T` from its arguments) compares equal to every arm, so the
                // arms are joined as if nothing was expected.
                let arm_expected = arm_context.clone().filter(|ty| !type_contains_error(ty));
                // In context each arm is checked against the expected type,
                // which also types an arm such as `None`.
                let mut result_ty: Option<TypeKind> = arm_expected.clone();
                // While every arm so far is a null constant (and gave the
                // result type), a later pointer arm replaces it.
                let mut null_result_arms: Option<Vec<&Expr>> = None;
                // While every arm so far is an integer literal (or diverges),
                // a float arm makes the result that float (C20fq).
                let mut integer_literal_arms_only = true;
                let mut arms_source = IntegerSource::Literal;
                // The arms that gave a value so far.
                let mut valued_arms: Vec<(&Expr, TypeKind)> = Vec::new();

                if arms.is_empty() {
                    self.push_error(expr.span, "S09", "match expression has no arms".to_string());
                }

                for arm in arms {
                    let (coverage, input) = initialization_match.arm(&arm.pattern);
                    self.restore_initialization(
                        input.as_ref().unwrap_or(&initialization_match.entry),
                    );
                    let previous_reachable = self.initialization_reachable;
                    self.initialization_reachable &= input.is_some();
                    let (mut arm_info, bindings) =
                        self.validate_match_pattern(&arm.pattern, &match_scrutinee_ty);
                    arm_info.span = arm.span;
                    arm_info.has_guard = arm.guard.is_some();

                    self.enter_scope();
                    // Payload slots include wildcards; substitute the actual enum
                    // arguments before assigning direct binding types.
                    let mut binding_types = std::collections::HashMap::new();
                    if matches!(arm.pattern.node, PatternKind::Struct { .. })
                        && let Some(scrutinee) = match_scrutinee_ty.as_ref()
                    {
                        self.struct_pattern_binding_types(&arm.pattern, scrutinee, &mut binding_types);
                    }
                    if matches!(arm.pattern.node, PatternKind::Variant { .. })
                        && let Some(scrutinee) = match_scrutinee_ty.as_ref()
                    {
                        self.variant_pattern_binding_types(&arm.pattern, scrutinee, &mut binding_types);
                    }
                    // `name => ...` binds the whole scrutinee value.
                    if let PatternKind::Bind(name) | PatternKind::RefBind(name) = &arm.pattern.node
                        && let Some(scrutinee) = match_scrutinee_ty.as_ref()
                    {
                        binding_types.insert(name.clone(), scrutinee.clone());
                    }
                    // `ref name` (D-047) binds a reference to the matched
                    // part: `&T` through `&E`, `&T!` through `&E!`; it needs
                    // a borrowed scrutinee.
                    let ref_bindings = crate::parser::ast::pattern_ref_bindings(&arm.pattern);
                    if !ref_bindings.is_empty() {
                        match &scrutinee_ty {
                            Some(TypeKind::Ref { .. } | TypeKind::MutRef { .. }) => {
                                let exclusive = matches!(&scrutinee_ty, Some(TypeKind::MutRef { .. }));
                                for name in &ref_bindings {
                                    if let Some(part) = binding_types.remove(name) {
                                        let inner = Box::new(Spanned::new(part, arm.pattern.span));
                                        let reference = if exclusive {
                                            TypeKind::MutRef { inner }
                                        } else {
                                            TypeKind::Ref { inner }
                                        };
                                        binding_types.insert(name.clone(), reference);
                                    }
                                }
                            }
                            Some(TypeKind::Error) | None => {}
                            Some(_) => self.push_error(
                                arm.pattern.span,
                                "S14",
                                "a `ref` binding needs a borrowed scrutinee: match `&value` (or `&value!` to change the part)"
                                    .to_string(),
                            ),
                        }
                    }
                    let by_value_types = || {
                        binding_types
                            .iter()
                            .filter(|(name, _)| !ref_bindings.contains(name))
                            .map(|(_, ty)| ty)
                    };
                    // A borrowed enum keeps its payloads: a pattern may test
                    // the variant and literals and copy out plain `Copy`
                    // payloads (numbers, `bool`, `str`, references, raw
                    // pointers), never move an owned one.
                    if borrowed_enum_scrutinee
                        && !Self::is_borrowed_enum_discriminant_pattern(&arm.pattern)
                    {
                        let readable = Self::is_borrowed_enum_read_pattern(&arm.pattern)
                            && by_value_types().all(|ty| self.is_plain_copy_type(ty));
                        if !readable {
                            self.push_error(
                                arm.pattern.span,
                                "S10",
                                "a borrowed enum's payload can be bound only when it is a plain `Copy` value (a number, `bool`, `str`, reference or raw pointer); bind a reference to it with `ref` (`Some(ref v)`) or match the owned value to move an owned payload out"
                                    .to_string(),
                            );
                        }
                    }
                    // The same for a struct reached through a reference: an
                    // owned field bound by value was moved out from under
                    // the reference (double free).
                    if matches!(&scrutinee_ty, Some(TypeKind::Ref { .. } | TypeKind::MutRef { .. }))
                        && matches!(arm.pattern.node, PatternKind::Struct { .. })
                        && !by_value_types().all(|ty| self.is_plain_copy_type(ty))
                    {
                        self.push_error(
                            arm.pattern.span,
                            "S10",
                            "a borrowed struct's field can be bound only when it is a plain `Copy` value (a number, `bool`, `str`, reference or raw pointer); bind a reference to it with `ref` (`P { ref a }`), borrow the field (`&p.a`) or match the owned value to move it out"
                                .to_string(),
                        );
                    }
                    // A bare binding of a value behind a reference copies the
                    // value: one that owns something stays with its owner
                    // (C20er: `match &v { p: p }` of `v: S { s: String }`
                    // handed out a second owner of `v.s`). Through an
                    // exclusive `&(&T!)!`, binding `p: &T!` reborrows the
                    // exclusive reference; loading `&T!` out of a shared
                    // `&&T!` is rejected.
                    let exclusive_scrutinee = matches!(&scrutinee_ty, Some(TypeKind::MutRef { .. }));
                    if matches!(&scrutinee_ty, Some(TypeKind::Ref { .. } | TypeKind::MutRef { .. }))
                        && matches!(&arm.pattern.node, PatternKind::Bind(name)
                            if !crate::parser::ast::is_qo_argument_name(name))
                        && !by_value_types().all(|ty| {
                            matches!(ty, TypeKind::Error)
                                || self.is_copy_type(ty)
                                || (exclusive_scrutinee
                                    && matches!(self.resolve_type_aliases(ty), TypeKind::MutRef { .. }))
                        })
                    {
                        self.push_error(
                            arm.pattern.span,
                            "S10",
                            "a value behind a reference can be bound by value only when it is `Copy`; bind the reference with `ref` (`ref p`), match the reference itself through a variable, or match the owned value to move it"
                                .to_string(),
                        );
                    }
                    for binding in bindings {
                        let ty = binding_types
                            .get(&binding)
                            .cloned()
                            .unwrap_or(TypeKind::Error);
                        self.declare(
                            binding,
                            Symbol {
                                kind: SymbolKind::Variable { mutable: false },
                                ty: Some(ty),
                                span: arm.pattern.span,
                                params: vec![],
                                used: false,
                                initialized: true,
                                is_import: false,
                                import_path: None,
                                const_value: None,
                                variadic: false,
                                attributes: Vec::new(),
                                public: false,
                                unsafe_fn: false,
                                generic_params: vec![],
                            },
                        );
                    }

                    // Guard effects flow to this body or the next matching arm,
                    // while pattern mismatches retain their original facts.
                    let fallback = self.initialization_snapshot();
                    let mut guard_condition = InitializationCondition {
                        truthy: input.clone(),
                        falsy: None,
                    };
                    if let Some(guard) = &arm.guard {
                        // Like the scrutinee, a guard is not the value of
                        // the `match` (plan C20hn).
                        let guard_eval = self.type_check_part(guard, reachable, None);
                        guard_condition = if input.is_some() {
                            self.take_initialization_condition(guard, &guard_eval)
                        } else {
                            InitializationCondition::default()
                        };
                        if let Some(guard_ty) = guard_eval.ty
                            && !matches!(guard_ty, TypeKind::Bool | TypeKind::Error)
                            && !Self::is_integer(&guard_ty)
                        {
                            self.push_error(
                                guard.span,
                                "S01",
                                format!("match guard must be bool or integer, got {}", guard_ty),
                            );
                        }
                    }

                    self.restore_initialization(
                        guard_condition.truthy.as_ref().unwrap_or(&fallback),
                    );
                    self.initialization_reachable &= guard_condition.truthy.is_some();
                    // An assignment arm has type `void` (plan C20bi).
                    let arm_eval = if crate::parser::ast::is_assignment_arm(&arm.expr) {
                        let assigned = self.type_check_expr(&arm.expr, reachable);
                        ExprEval { ty: assigned.ty.map(|_| TypeKind::Void), const_value: None }
                    } else {
                        self.type_check_expr_expected(&arm.expr, reachable, arm_context.as_ref())
                    };
                    let output = if guard_condition.truthy.is_some() {
                        self.take_initialization_condition(&arm.expr, &arm_eval)
                    } else {
                        InitializationCondition::default()
                    };
                    let arm_value = strip_expr_groups(&arm.expr);
                    if self.is_variadic_buffer_reference(arm_value) {
                        self.push_error(
                            arm_value.span,
                            "S07",
                            "cannot yield a variadic buffer reference from an `if` or `match` expression; bind `&items!` to a local variable instead".to_string(),
                        );
                    }
                    self.exit_scope_collect();
                    self.initialization_reachable = previous_reachable;
                    initialization_match.finish_arm(&coverage, guard_condition.falsy, output);

                    let arm_diverges = arm_eval
                        .ty
                        .as_ref()
                        .is_some_and(|ty| matches!(self.resolve_type_aliases(ty), TypeKind::Never));
                    if let Some(arm_ty) = arm_eval.ty {
                        // A null `0` arm beside a pointer arm (or a pointer
                        // expected) is that pointer, in either order.
                        let arm_ty = self.null_constant_beside_pointer(
                            &arm.expr,
                            &arm_ty,
                            result_ty.as_ref().or(arm_expected.as_ref()),
                        );
                        // Every arm before a pointer arm was a null constant
                        // of it: the result is that pointer.
                        if let Some(earlier) = &mut null_result_arms {
                            if self.is_nullable_pointer(&arm_ty)
                                && earlier.iter().all(|earlier| self.null_constant_fits(earlier, &arm_ty))
                            {
                                result_ty = Some(arm_ty.clone());
                                null_result_arms = None;
                            } else if Self::is_null_constant(&arm.expr) {
                                earlier.push(&arm.expr);
                            } else if !matches!(self.resolve_type_aliases(&arm_ty), TypeKind::Never) {
                                // A diverging arm (`panic(..)`) gives no value.
                                null_result_arms = None;
                            }
                        }
                        // A diverging arm gives no value: the first arm that
                        // does gives the result type (C20fb: `match c { 0:
                        // panic(..), _: clear }` had type `!`, which converts
                        // to anything).
                        if !arm_diverges
                            && result_ty
                                .as_ref()
                                .is_some_and(|ty| matches!(self.resolve_type_aliases(ty), TypeKind::Never))
                        {
                            result_ty = None;
                        }
                        // Arms of `*T!` and `*T` give a `*T` (the weaker access),
                        // in either order.
                        if let (
                            Some(TypeKind::RawPtr { exclusive: true, .. }),
                            TypeKind::RawPtr { exclusive: false, .. },
                        ) = (&result_ty, &arm_ty)
                            && self.types_compatible(&arm_ty, result_ty.as_ref().unwrap())
                        {
                            result_ty = Some(arm_ty.clone());
                        }
                        // `if c { K { .. } } else { x }` for a `dyn Val`: the
                        // arms become trait objects one by one (plan C20gh).
                        if let (Some(current), false) = (&result_ty, arm_diverges)
                            && let Some(object) = self.joining_trait_object(
                                self.contextual_expected_types.last(),
                                current,
                                &arm_ty,
                            )
                        {
                            for (earlier, earlier_ty) in &valued_arms {
                                self.check_expr_compat(earlier, &object, earlier_ty);
                            }
                            result_ty = Some(object);
                        }
                        if !arm_diverges {
                            valued_arms.push((&arm.expr, arm_ty.clone()));
                        }
                        let arm_ty = match &mut result_ty {
                            Some(current) if arm_expected.is_none() => self.join_open_types(current, arm_ty),
                            _ => arm_ty,
                        };
                        if let Some(current) = &result_ty {
                            let (current_resolved, arm_resolved) =
                                (self.resolve_type_aliases(current), self.resolve_type_aliases(&arm_ty));
                            // An `&X!` arm of an `&X` result lends like an
                            // argument (the view is loaded where `&X` is one).
                            let lends = matches!(
                                (&current_resolved, &arm_resolved),
                                (TypeKind::Ref { .. }, TypeKind::MutRef { .. })
                            );
                            // A concrete arm of a trait-object result becomes
                            // one (`if c { x } else { K { .. } }` of `x: dyn Val`
                            // read the `K` as a trait object: C20fc), and an
                            // integer-literal array arm converts to a float array
                            // while a non-literal integer array is S01 (C20fq).
                            let converts = matches!(
                                (&current_resolved, &arm_resolved),
                                (TypeKind::Dyn { .. }, TypeKind::Named { .. })
                            ) || (self.array_holds_dyn(current) && !self.array_holds_dyn(&arm_ty))
                                || (self.array_holds_float(current) && !self.array_holds_float(&arm_ty))
                                // An arm must be a value of the expected
                                // integer type (`const r: u8 = if c { w }
                                // else { 1 }` of `w: u32`, plan C20kb).
                                || (arm_expected.is_some()
                                    && (self.integers_differ(current, &arm_ty)
                                        || (Self::is_float(&current_resolved) && Self::is_float(&arm_resolved))));
                            let current = current.clone();
                            // Integer literal arms so far, then a float arm
                            // (`if c { 1 } else { 2.5 }` with no expected
                            // type): the result is that float, and the
                            // literal arms are retyped below (C20fq).
                            if arm_expected.is_none()
                                && integer_literal_arms_only
                                && Self::is_integer(&current_resolved)
                                && Self::is_float(&arm_resolved)
                            {
                                result_ty = Some(arm_ty.clone());
                            } else if arm_expected.is_none()
                                && let Some(joined) = self.joined_integer_type(
                                    (&current, arms_source),
                                    (&arm_ty, self.integer_source(&arm.expr)),
                                )
                            {
                                result_ty = Some(joined);
                            } else if arm_expected.is_none() && self.integers_differ(&current, &arm_ty) {
                                self.push_error(
                                    arm.span,
                                    "S01",
                                    format!(
                                        "match arm type mismatch: expected {current}, got {arm_ty}; convert one explicitly with `as`"
                                    ),
                                );
                            } else if arms_source != IntegerSource::Value
                                && Self::is_integer(&current_resolved)
                                && self.is_bare_type_parameter(&arm_ty)
                            {
                                // `if c { 1 } else { x }` of `x: T` is a `T`.
                                for literal in arms {
                                    self.defer_integer_literals_for_type_parameter(&literal.expr, &arm_ty);
                                }
                                result_ty = Some(arm_ty.clone());
                            } else if arm_expected.is_none()
                                && self.is_bare_type_parameter(&current)
                                && crate::evaluation::integer_literal_value(&arm.expr).is_none()
                                && self.is_untyped_integer(&arm.expr)
                            {
                                // `1 << n` beside `x: T` is typed below.
                            } else if !(if lends || converts {
                                self.check_expr_compat(&arm.expr, &current, &arm_ty)
                            } else {
                                self.compatible_in_template(&arm.expr, &current, &arm_ty)
                            })
                                // An integer value is not a float arm's float: only
                                // an integer literal arm takes the float (C20fq).
                                || (Self::is_float(&current_resolved)
                                    && Self::is_integer(&arm_resolved)
                                    && !self.is_integer_literal_value(&arm.expr))
                            {
                                self.push_error(
                                    arm.span,
                                    "S01",
                                    format!(
                                        "match arm type mismatch: expected {}, got {}",
                                        current, arm_ty
                                    ),
                                );
                            }
                        } else {
                            if Self::is_null_constant(&arm.expr) {
                                null_result_arms = Some(vec![&arm.expr]);
                            }
                            result_ty = Some(arm_ty);
                        }
                    }

                    if !(arm_diverges || self.is_integer_literal_value(&arm.expr)) {
                        integer_literal_arms_only = false;
                    }
                    if !arm_diverges {
                        arms_source = arms_source.max(self.integer_source(&arm.expr));
                    }
                    arm_infos.push(arm_info);
                }

                let (condition, exhaustive, exhausted) = initialization_match.finish();
                if exhausted {
                    self.push_error(
                        expr.span,
                        "S14",
                        "match initialization analysis exceeded its 1,000,000-step fact budget"
                            .to_string(),
                    );
                }
                self.restore_initialization(
                    condition
                        .normal()
                        .as_ref()
                        .unwrap_or(&self.initialization_snapshot()),
                );
                if !exhausted
                    && !exhaustive
                    && result_ty
                        .as_ref()
                        .is_some_and(|ty| !matches!(ty, TypeKind::Void | TypeKind::Error))
                    && match_scrutinee_ty.as_ref().is_some_and(|ty| {
                        matches!(ty, TypeKind::Bool | TypeKind::Str | TypeKind::Ref { .. })
                            || Self::is_integer(ty)
                            || Self::is_float(ty)
                    })
                {
                    self.push_error(expr.span, "S09", "non-exhaustive match may leave its result uninitialized; add a catch-all arm".to_string());
                }
                initialization_condition = Some(condition);
                self.match_candidates.push(MatchCandidate {
                    span: expr.span,
                    scrutinee_ty: match_scrutinee_ty,
                    arms: arm_infos,
                });

                if let Some(result) = &result_ty {
                    self.complete_open_values(&valued_arms, result, "match arm");
                }

                // An aggregate holding references (`Option[&T]`, a struct with
                // a `&T` field) is tracked per arm by the borrow checker; a
                // bare reference result is not yet (D-037).
                // A bare reference result is tracked when every arm yields a
                // payload bound from a place scrutinee or a lexical reference
                // (D-038 item 7).
                if let Some(result) = result_ty.clone() {
                    for arm in arms {
                        self.defer_integer_literals_for_type_parameter(&arm.expr, &result);
                    }
                }
                // A literal arm beside a `u8` one is a `u8` (plan C20gb).
                if let Some(result) = &result_ty {
                    let literals_only = self.is_untyped_integer(expr);
                    for arm in arms {
                        if !integer_literal_arms_only {
                            self.check_literal_parts_range(&arm.expr, result);
                        }
                        if literals_only {
                            self.type_literals_together(&arm.expr, result);
                        } else {
                            self.type_untyped_integer(&arm.expr, result);
                        }
                    }
                }
                // Integer literal arms of a float result are that float (C20fq).
                if let Some(float_ty) = result_ty
                    .as_ref()
                    .map(|ty| self.resolve_type_aliases(ty))
                    .filter(|ty| Self::is_float(ty))
                {
                    for arm in arms {
                        self.retype_float_literals(&arm.expr, &float_ty);
                    }
                }
                let discarded = self.discarded_match_span == Some((expr.span.start, expr.span.end));
                if !discarded && result_ty.as_ref().is_some_and(|ty| match ty {
                    TypeKind::Ref { .. } | TypeKind::MutRef { .. } => {
                        contains_non_string_reference(ty) && !self.match_yields_lexical_references(scrutinee, arms)
                    }
                    // A value holding a reference out of an arm's own
                    // binding (`e: Some(e.me())`, batch 5 review).
                    other => {
                        contains_untracked_reference(other)
                            || self.bc_may_hold_storage_reference(other) && arms.iter().any(|arm| self.arm_lends_its_binding(arm))
                    }
                }) {
                    self.push_error(
                        expr.span,
                        "S10",
                        "this `match` would yield a reference into an arm's own pattern binding, which ends with the arm; yield a reference stored in the payload, a reference to a named place, or bind the value to a local first"
                            .to_string(),
                    );
                }

                ExprEval {
                    ty: result_ty,
                    const_value: None,
                }
            }
            ExprKind::CompoundAssign { target, op, value } => 'compound: {
                let target_eval = self.type_check_part(target, reachable, None);
                self.analyze_assign_target(target);
                let value_eval = self.type_check_part(value, reachable, None);

                let bin_op = match op {
                    CompoundAssignOp::Add => BinOpKind::Add,
                    CompoundAssignOp::Sub => BinOpKind::Sub,
                    CompoundAssignOp::Mul => BinOpKind::Mul,
                    CompoundAssignOp::Div => BinOpKind::Div,
                    CompoundAssignOp::Mod => BinOpKind::Mod,
                };
                // D-035: `s += x` on a `String` (or a type with an operator
                // method) is `s = s + x`; a `str` target cannot hold the
                // owned result.
                let target_is_view = target_eval
                    .ty
                    .as_ref()
                    .is_some_and(|ty| is_string_view_type(&self.resolve_type_aliases(ty)));
                if !target_is_view
                    && let Some(eval) = self.operator_call(
                        expr.span,
                        &bin_op,
                        &ExprEval { ty: target_eval.ty.clone(), const_value: None },
                        &value_eval,
                    )
                {
                    // A `String` target appends in place (one evaluation of
                    // the place, no move out of a field or element).
                    if let Some((_, OperatorCall::Function(name))) = self.operator_calls.last()
                        && (name == "string.__string_plus_str" || name == "string.__string_plus_string")
                    {
                        let owned_value = name == "string.__string_plus_string";
                        self.operator_calls.last_mut().expect("recorded").1 = OperatorCall::Append { owned_value };
                    } else if !matches!(target.node, ExprKind::Ident(_))
                        && self.operator_calls.last().is_some_and(|(recorded, _)| *recorded == expr.span)
                    {
                        // Not lowered: the final analysis reports it again.
                        self.operator_calls.pop();
                        self.push_error(
                            target.span,
                            "S06",
                            "a compound assignment through an operator trait needs a local variable; write `place = place + value`".to_string(),
                        );
                    }
                    break 'compound eval;
                }
                let mut value_eval = value_eval;
                let literal = self.is_untyped_integer(value);
                self.integer_beside_integer(&bin_op, value, &mut value_eval, target, &target_eval);
                self.check_arithmetic_operands(
                    expr.span,
                    ArithmeticOp::Compound(op.clone()),
                    (target_eval.ty.as_ref(), false),
                    (value_eval.ty.as_ref(), literal),
                );
                // `x += 2` of `x: f64` adds the float 2; `x += n` of `n: i64`
                // is S01 (C20fq).
                self.check_binary_signedness(expr.span, &bin_op, target, value, &target_eval, &value_eval);
                let ty = match self.integer_operand_as_float(value, &mut value_eval, target_eval.ty.as_ref()) {
                    Ok(()) => {
                        let ty = self.infer_binary_type(expr.span, &bin_op, &target_eval.ty, &value_eval.ty);
                        // `b += w` is `b = b + w`: the `u32` sum of `b: u8`
                        // and `w: u32` is no `u8` (D-051).
                        let referent = |ty: &TypeKind| match self.resolve_type_aliases(ty) {
                            TypeKind::Ref { inner } | TypeKind::MutRef { inner } => self.resolve_type_aliases(&inner.node),
                            ty => ty,
                        };
                        if let (Some(target_ty), Some(value_ty)) =
                            (target_eval.ty.as_ref().map(referent), value_eval.ty.as_ref().map(referent))
                            && Self::is_wider_integer(&value_ty, &target_ty)
                        {
                            self.push_error(
                                value.span,
                                "S01",
                                format!(
                                    "type mismatch in compound assignment: the result is a `{value_ty}`, which does not fit the `{target_ty}` target; convert the value with `as {target_ty}`"
                                ),
                            );
                        }
                        ty
                    }
                    Err(float_ty) => {
                        let value_ty = value_eval.ty.as_ref().map_or("?".to_string(), ToString::to_string);
                        self.push_error(
                            value.span,
                            "S01",
                            format!(
                                "expected `{float_ty}`, found `{value_ty}`; an integer value is not a float, convert it explicitly with `as {float_ty}`"
                            ),
                        );
                        None
                    }
                };
                self.mark_arithmetic_operand_autoderef(value, value_eval.ty.as_ref());
                self.mark_binary_autoderef(target, &target_eval.ty, value, &value_eval.ty);
                ExprEval {
                    ty,
                    const_value: None,
                }
            }
            ExprKind::IncDec { expr: inner, .. } => {
                let inner_eval = self.type_check_part(inner, reachable, None);
                self.analyze_assign_target(inner);

                self.check_arithmetic_op(
                    expr.span,
                    ArithmeticOp::Increment,
                    inner_eval.ty.as_ref(),
                    None,
                );
                if inner_eval
                    .ty
                    .as_ref()
                    .is_some_and(|ty| Self::is_integer(&self.resolve_type_aliases(ty)))
                {
                    self.require_language_panic();
                }
                ExprEval {
                    ty: inner_eval.ty,
                    const_value: None,
                }
            }
            ExprKind::ArrayLit(elems) if elems.is_empty() => {
                ExprEval { ty: Some(self.empty_array_type(expr.span)), const_value: None }
            }
            ExprKind::ArrayLit(elems) => {
                let expected_elem_ty = self
                    .contextual_expected_types
                    .last()
                    .map(|expected| self.resolve_type_aliases(expected))
                    .and_then(|resolved| match resolved {
                        TypeKind::Array { elem_ty, .. } => Some(elem_ty.node),
                        _ => None,
                    });
                let mut elem_ty: Option<TypeKind> = None;
                // While every element so far is a null constant (and gave
                // the element type), a later pointer element replaces it.
                let mut null_elements: Option<Vec<&Expr>> = None;
                // `&X!` elements typed before an `&X` element make the
                // elements `&X`: each then lends. A diverging element blocks
                // it: its value may be an unlent `&X!` (C20fb).
                let mut exclusive_elements: Vec<(&Expr, TypeKind)> = Vec::new();
                let mut lent_exclusive: Option<(Span, TypeKind)> = None;
                let mut diverging = false;
                // A bare `None` (`[Some(&s), None]`) takes its payload type
                // from the other elements: it is checked after them.
                let bare_none = |elem: &Expr| match &strip_expr_groups(elem).node {
                    ExprKind::Ident(name) => name == "None",
                    ExprKind::Field { object, name: field, .. } => {
                        field == "None" && matches!(&object.node, ExprKind::Ident(name) if name == "Option")
                    }
                    _ => false,
                };
                let ordered: Vec<&Expr> = elems
                    .iter()
                    .filter(|elem| !bare_none(elem))
                    .chain(elems.iter().filter(|elem| bare_none(elem)))
                    .collect();
                // While every element so far is an integer literal (or
                // diverges), a float element makes the element type that
                // float (`[1, 2.5]`); the literals are retyped below (C20fq).
                let mut integer_literal_elements_only = true;
                let mut elements_source = IntegerSource::Literal;
                // The elements that gave a value so far.
                let mut valued: Vec<(&Expr, TypeKind)> = Vec::new();
                for elem in ordered {
                    let eval = if bare_none(elem) && elem_ty.is_some() {
                        let expected = elem_ty.clone();
                        self.type_check_expr_expected(elem, reachable, expected.as_ref())
                    } else if let Some(expected) = &expected_elem_ty {
                        self.type_check_expr_expected(elem, reachable, Some(expected))
                    } else {
                        self.type_check_expr(elem, reachable)
                    };
                    if self.is_variadic_buffer_reference(elem) {
                        self.push_error(
                            elem.span,
                            "S07",
                            "cannot store a variadic buffer reference in an array; bind `&items!` to a local variable instead".to_string(),
                        );
                    }
                    // A null `0` element beside a pointer element is that
                    // pointer, in either order.
                    let got = eval.ty.as_ref().map(|got| self.null_constant_beside_pointer(elem, got, elem_ty.as_ref()));
                    if let Some(earlier) = &mut null_elements
                        && elem_ty.is_some()
                    {
                        if let Some(got) = got.as_ref().filter(|got| self.is_nullable_pointer(got))
                            && earlier.iter().all(|earlier| self.null_constant_fits(earlier, got))
                        {
                            elem_ty = Some(got.clone());
                            null_elements = None;
                        } else if Self::is_null_constant(elem) {
                            earlier.push(elem);
                        } else if !got
                            .as_ref()
                            .is_some_and(|got| matches!(self.resolve_type_aliases(got), TypeKind::Never))
                        {
                            // A diverging element (`panic(..)`) gives no value.
                            null_elements = None;
                        }
                    }
                    let diverges = got
                        .as_ref()
                        .is_some_and(|got| matches!(self.resolve_type_aliases(got), TypeKind::Never));
                    diverging |= diverges;
                    // A diverging element gives no value: the first one that
                    // does gives the element type (C20fb).
                    if !diverges
                        && elem_ty
                            .as_ref()
                            .is_some_and(|ty| matches!(self.resolve_type_aliases(ty), TypeKind::Never))
                    {
                        elem_ty = None;
                    }
                    // `[K { .. }, M { .. }]` for `[dyn Val; 2]` (plan C20gh).
                    if let (Some(current), Some(got), false) = (&elem_ty, &got, diverges)
                        && let Some(object) = self.joining_trait_object(expected_elem_ty.as_ref(), current, got)
                    {
                        for (earlier, earlier_ty) in &valued {
                            self.check_expr_compat(earlier, &object, earlier_ty);
                        }
                        elem_ty = Some(object);
                    }
                    if let (Some(got), false) = (&got, diverges) {
                        valued.push((elem, got.clone()));
                    }
                    let got = match (&mut elem_ty, got) {
                        (Some(current), Some(got)) => Some(self.join_open_types(current, got)),
                        (_, got) => got,
                    };
                    if let (Some(current), Some(got)) = (&elem_ty, &got)
                        && self.exclusive_elements_lend_as(current, got)
                    {
                        lent_exclusive = Some((elem.span, current.clone()));
                        let shared = got.clone();
                        for (earlier, earlier_ty) in std::mem::take(&mut exclusive_elements) {
                            self.check_expr_compat(earlier, &shared, &earlier_ty);
                        }
                        elem_ty = Some(shared);
                    }
                    if let (Some(current), Some(got)) = (&elem_ty, &got)
                        && matches!(
                            (self.resolve_type_aliases(current), self.resolve_type_aliases(got)),
                            (TypeKind::MutRef { .. }, TypeKind::MutRef { .. })
                        )
                    {
                        exclusive_elements.push((elem, got.clone()));
                    }
                    if let (Some(expected), Some(got)) = (&elem_ty, &got) {
                        let (expected_resolved, got_resolved) =
                            (self.resolve_type_aliases(expected), self.resolve_type_aliases(got));
                        // An `&X!` element beside `&X` elements lends like an
                        // argument (the view is loaded where `&X` is one).
                        let lends = matches!(
                            (&expected_resolved, &got_resolved),
                            (TypeKind::Ref { .. }, TypeKind::MutRef { .. })
                        );
                        let (expected, got) = (expected.clone(), got.clone());
                        if lends {
                            lent_exclusive = Some((elem.span, got.clone()));
                        }
                        // A concrete element beside trait objects (`[x, K { .. }]`
                        // of `x: dyn Val`) becomes one too (C20fc), and a nested
                        // integer-literal array beside a float array converts per
                        // element while a non-literal integer array is S01 (C20fq).
                        let converts = matches!(
                            (&expected_resolved, &got_resolved),
                            (TypeKind::Dyn { .. }, TypeKind::Named { .. })
                        ) || (self.array_holds_dyn(&expected) && !self.array_holds_dyn(&got))
                            || (self.array_holds_float(&expected) && !self.array_holds_float(&got));
                        if (integer_literal_elements_only
                            && Self::is_integer(&expected_resolved)
                            && Self::is_float(&got_resolved))
                            || (elements_source != IntegerSource::Value
                                && Self::is_integer(&expected_resolved)
                                && self.is_bare_type_parameter(&got))
                        {
                            elem_ty = Some(got.clone());
                        } else if let Some(joined) = self.joined_integer_type(
                            (&expected, elements_source),
                            (&got, self.integer_source(elem)),
                        ) {
                            // A literal takes the declared type, unless the
                            // value beside it does not fit there.
                            let value = match (elements_source, self.integer_source(elem)) {
                                (IntegerSource::Value, IntegerSource::Value) => Some(None),
                                (IntegerSource::Value, _) => Some(self.innermost_integer(&expected)),
                                (_, IntegerSource::Value) => Some(self.innermost_integer(&got)),
                                _ => None,
                            };
                            let declared = expected_elem_ty.clone().filter(|ty| {
                                self.innermost_integer(ty).is_some_and(|declared| match &value {
                                    None => true,
                                    Some(value) => value.as_ref().is_some_and(|value| Self::integer_widens(value, &declared)),
                                })
                            });
                            elem_ty = Some(declared.unwrap_or(joined));
                        } else if self.is_bare_type_parameter(&expected)
                            && crate::evaluation::integer_literal_value(elem).is_none()
                            && self.is_untyped_integer(elem)
                        {
                            // `1 << n` beside `x: T` is typed below.
                        } else if self.integers_differ(&expected, &got) {
                            // Elements of a declared array are compared
                            // with its element type instead.
                            if !expected_elem_ty.as_ref().is_some_and(|ty| self.innermost_is_integer(ty)) {
                                self.push_error(
                                    elem.span,
                                    "S01",
                                    format!(
                                        "array element type mismatch: expected {expected}, got {got}; convert one explicitly with `as`"
                                    ),
                                );
                            }
                        } else if !(if lends || converts {
                            self.check_expr_compat(elem, &expected, &got)
                        } else {
                            self.compatible_in_template(elem, &expected, &got)
                        })
                            // An integer value is not a float element
                            // (`[x, n]` of `n: i64`): its bits would be read
                            // as the float (C20fq).
                            || (Self::is_float(&expected_resolved)
                                && Self::is_integer(&got_resolved)
                                && !self.is_integer_literal_value(elem))
                        {
                            self.push_error(
                                elem.span,
                                "S01",
                                format!(
                                    "array element type mismatch: expected {}, got {}",
                                    expected, got
                                ),
                            );
                        }
                    } else if elem_ty.is_none() {
                        if Self::is_null_constant(elem) {
                            null_elements = Some(vec![elem]);
                        }
                        if got
                            .as_ref()
                            .is_some_and(|ty| matches!(self.resolve_type_aliases(ty), TypeKind::MutRef { .. }))
                        {
                            exclusive_elements.push((elem, got.clone().unwrap()));
                        }
                        elem_ty = got;
                    }
                    if !(diverges || self.is_integer_literal_value(elem)) {
                        integer_literal_elements_only = false;
                    }
                    if !diverges {
                        elements_source = elements_source.max(self.integer_source(elem));
                    }
                }
                if let Some(element) = &elem_ty {
                    self.complete_open_values(&valued, element, "array element");
                }
                // The element type is the first element's, so a literal
                // before a `T` element (`[1, x]`) is deferred too.
                let parameter_element = elem_ty.clone().into_iter().chain(elems.iter().filter_map(|elem| {
                    self.latest_annotation(elem.span).and_then(|annotation| annotation.ty.clone())
                })).find(|ty| self.is_bare_type_parameter(ty));
                if let Some(element) = parameter_element {
                    for elem in elems {
                        self.defer_integer_literals_for_type_parameter(elem, &element);
                    }
                }
                // A literal beside a `u8` value is a `u8` (`[x, 300]`).
                if let Some(element) = &elem_ty {
                    let literals_only = self.is_untyped_integer(expr);
                    for elem in elems {
                        if !integer_literal_elements_only {
                            self.check_literal_parts_range(elem, element);
                        }
                        if literals_only {
                            self.type_literals_together(elem, element);
                        } else {
                            self.type_untyped_integer(elem, element);
                        }
                    }
                }
                // Integer literal elements of a float array are that float.
                if let Some(float_ty) =
                    elem_ty.as_ref().map(|ty| self.resolve_type_aliases(ty)).filter(Self::is_float)
                {
                    for elem in elems {
                        self.retype_float_literals(elem, &float_ty);
                    }
                }
                if let (Some((span, exclusive)), true, Some(shared)) = (&lent_exclusive, diverging, &elem_ty) {
                    self.push_error(
                        *span,
                        "S01",
                        format!(
                            "array element type mismatch: expected {shared}, got {exclusive} (a diverging element keeps the elements apart)"
                        ),
                    );
                }
                let len = elems.len() as u64;
                // References and views in elements are tracked like struct
                // fields (D-038 item 3); references to references are not.
                if elem_ty.as_ref().is_some_and(contains_untracked_reference) {
                    self.push_error(
                        expr.span,
                        "S10",
                        "fixed arrays cannot store reference-returning function types yet".to_string(),
                    );
                }
                // Fixed arrays are contiguous register blocks whose elements
                // must each fit one slot; nested multi-slot elements are
                let elem_spanned = elem_ty
                    .clone()
                    .map(|k| crate::parser::ast::Spanned::new(k, expr.span));
                let ty = elem_spanned.map(|e| TypeKind::Array {
                    elem_ty: Box::new(e),
                    len,
                });
                ExprEval {
                    ty,
                    const_value: None,
                }
            }
            ExprKind::Index { object, indices } => {
                let obj_eval = self.type_check_part(object, reachable, None);
                let object_value_ty = obj_eval
                    .ty
                    .as_ref()
                    .map(|ty| self.resolve_type_aliases(ty))
                    .map(|ty| match ty {
                        TypeKind::Ref { inner } | TypeKind::MutRef { inner } => {
                            self.resolve_type_aliases(&inner.node)
                        }
                        other => other,
                    });
                // Named type that explicitly implements the Index trait → dispatch to Type.index.
                // Checks trait_impls registry so accidental `fn index` methods don't trigger [].
                let maybe_index_mangled = if let Some(object_ty) = &object_value_ty {
                    let tn = super::declare::type_kind_base_name(object_ty);
                    let implements_index = self
                        .trait_impls
                        .get(tn.as_str())
                        .map(|ts| ts.contains("Index"))
                        .unwrap_or(false);
                    if implements_index {
                        let m = format!("{}.index", tn);
                        if self.resolve_for_read(&m).is_some() {
                            Some(m)
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                } else {
                    None
                };
                // `[]` loads its object through one reference: `rr[i]` of `rr:
                // &&W` passed `&&W` where `&W` is expected (C20fk review 3),
                // `r[1]` of `r: &&[i64; 3]` read the reference as the array
                // (C20eq review), `rr[i]` of `rr: &&str` the reference as the
                // view (batch 4 review 2).
                if matches!(object_value_ty, Some(TypeKind::Ref { .. } | TypeKind::MutRef { .. })) {
                    self.push_error(
                        object.span,
                        "S04",
                        "`[]` through a reference to a reference is not supported; dereference it first (`(*r)[i]`)"
                            .to_string(),
                    );
                    for index in indices {
                        self.type_check_part(index, reachable, None);
                    }
                    return ExprEval::default();
                }
                // The operands are `index`'s arguments: each is typed with
                // its parameter as expected type, as in `g.index(i)` (C20fk).
                let index_params: Vec<Option<TypeKind>> = maybe_index_mangled
                    .as_ref()
                    .and_then(|mangled| self.resolve_symbol(mangled).map(|sym| (mangled, sym)))
                    .map(|(mangled, sym)| {
                        let (generic_params, substitution) =
                            self.index_receiver_substitution(mangled, &sym, object_value_ty.as_ref());
                        let unbound: Vec<String> = generic_params
                            .iter()
                            .filter(|param| !substitution.contains_key(*param))
                            .cloned()
                            .collect();
                        sym.params
                            .iter()
                            .skip(1)
                            .map(|param| {
                                (!type_mentions_any(param, &unbound))
                                    .then(|| substitute_type_kind(param, &substitution))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let idx_evals: Vec<ExprEval> = indices
                    .iter()
                    .enumerate()
                    .map(|(position, index)| match index_params.get(position).cloned().flatten() {
                        Some(param) => self.type_check_expr_expected(index, reachable, Some(&param)),
                        None => self.type_check_part(index, reachable, None),
                    })
                    .collect();

                let index_reads_value =
                    self.place_write_target_span != Some((expr.span.start, expr.span.end));
                let elem_ty = if let Some(mangled) = maybe_index_mangled {
                    if index_reads_value {
                        resolved_method = Some(mangled.clone());
                    }
                    let from = self
                        .current_function
                        .last()
                        .cloned()
                        .unwrap_or_else(|| "__program__".to_string());
                    if index_reads_value {
                        self.add_dependency_edge(DependencyKind::Call, &from, &mangled);
                    }
                    if let Some(sym) = self.resolve_symbol(&mangled) {
                        if index_reads_value && sym.unsafe_fn && self.unsafe_depth == 0 {
                            self.push_error(
                                expr.span,
                                "S11",
                                format!(
                                    "call to unsafe `[]` operator on `{}` requires unsafe block",
                                    mangled
                                ),
                            );
                        }
                        let (generic_params, substitution) =
                            self.index_receiver_substitution(&mangled, &sym, object_value_ty.as_ref());
                        let substituted_params: Vec<TypeKind> = sym
                            .params
                            .iter()
                            .map(|param| substitute_type_kind(param, &substitution))
                            .collect();
                        // The operands are `index`'s arguments: they are
                        // checked as in `g.index(i)` (plan C20fk), except that
                        // any integer indexes a 64-bit integer parameter, as
                        // built-in indexing does (`a[i]` of `i: i32`): the
                        // full value reaches `index`. A narrower parameter
                        // takes its own type, since `index` may rely on its
                        // range.
                        if indices.len() != index_params.len() {
                            self.push_error(
                                expr.span,
                                "S08",
                                format!(
                                    "`[]` on `{}` takes {} index(es), got {}",
                                    object_value_ty.as_ref().map(|ty| ty.to_string()).unwrap_or_default(),
                                    index_params.len(),
                                    indices.len()
                                ),
                            );
                        }
                        for (position, (index, eval)) in indices.iter().zip(&idx_evals).enumerate() {
                            let (Some(Some(param)), Some(actual)) = (index_params.get(position), &eval.ty)
                            else {
                                continue;
                            };
                            if matches!(
                                self.resolve_type_aliases(param),
                                TypeKind::Int64 | TypeKind::Uint64 | TypeKind::Isize | TypeKind::Usize
                            ) && Self::is_integer(&self.resolve_type_aliases(actual))
                                && crate::evaluation::integer_literal_value(index).is_none()
                            {
                                continue;
                            }
                            self.complete_sum_argument(index, actual, param);
                            if !self.check_argument_compat(index, param, actual) {
                                self.push_error(
                                    index.span,
                                    "S08",
                                    format!("index {}: expected {}, got {}", position + 1, param, actual),
                                );
                            }
                        }
                        let return_ty = sym
                            .ty
                            .as_ref()
                            .map(|ty| substitute_type_kind(ty, &substitution));
                        // Like a method call, the specialization is named by the
                        // receiver's type arguments: an impl for `Q[String]`
                        // binds no parameters of its own (plan C20im).
                        let receiver_arguments: Vec<TypeKind> = match &object_value_ty {
                            Some(TypeKind::Named { type_args, .. }) => {
                                type_args.iter().map(|argument| self.resolve_type_aliases(&argument.node)).collect()
                            }
                            _ => Vec::new(),
                        };
                        if index_reads_value && !(substitution.is_empty() && receiver_arguments.is_empty()) {
                            let from_receiver = !receiver_arguments.is_empty();
                            let type_args: Vec<TypeKind> = if from_receiver {
                                receiver_arguments
                            } else {
                                generic_params
                                    .iter()
                                    .filter_map(|param| substitution.get(param))
                                    .map(|argument| self.resolve_type_aliases(argument))
                                    .collect()
                            };
                            if !self
                                .validate_specialization_identity(&mangled, &type_args, expr.span)
                            {
                                return ExprEval::default();
                            }
                            self.record_fn_value_layout(
                                &mangled,
                                &type_args,
                                &substituted_params,
                                return_ty.as_ref(),
                                sym.variadic,
                                expr.span,
                            );
                            if from_receiver || type_args.len() == generic_params.len() {
                                let mono_name = mangle_monomorphized(&mangled, &type_args);
                                if !self.has_monomorphization(&mangled, &type_args, &mono_name) {
                                    self.monomorphizations.push(MonomorphizationInfo {
                                        fn_name: mangled.clone(),
                                        type_args,
                                        mangled_name: mono_name.clone(),
                                    });
                                }
                                self.add_dependency_edge(DependencyKind::Call, &from, &mono_name);
                            }
                        }
                        return_ty
                    } else {
                        None
                    }
                } else if let Some(param_ty @ TypeKind::Named { name, type_args }) = &object_value_ty
                    && type_args.is_empty()
                    && self.current_generic_params.iter().any(|scope| scope.contains(name))
                {
                    // `c[i]` with `c: C` and `C: Index[..]`: the bound's
                    // `index`. Recording it as a bound method call makes each
                    // specialization compile its concrete `index` (without it
                    // `c[0]` read the value as an array: plan C20ce).
                    if index_reads_value {
                        let result = self
                            .bounded_generic_method(Some(param_ty), "index", expr.span)
                            .flatten();
                        self.check_bound_call_arguments(
                            Some(param_ty),
                            "index",
                            indices,
                            &idx_evals,
                            expr.span,
                            true,
                        );
                        result
                    } else {
                        self.push_error(
                            expr.span,
                            "S04",
                            format!("cannot assign through `[]` on the type parameter `{name}`"),
                        );
                        None
                    }
                } else {
                    let builtin_index = matches!(
                        &object_value_ty,
                        Some(
                            TypeKind::Array { .. }
                                | TypeKind::Slice { .. }
                                | TypeKind::FlexibleArray { .. }
                                | TypeKind::Bytes
                        )
                    );
                    if builtin_index && indices.len() != 1 {
                        self.push_error(
                            expr.span,
                            "S06",
                            format!(
                                "indexing this value requires exactly one index, got {}",
                                indices.len()
                            ),
                        );
                    }

                    if let (Some(TypeKind::Array { len, .. }), Some(first_eval)) =
                        (&object_value_ty, idx_evals.first())
                        && let Some(ConstValue::Int(index)) = first_eval.const_value
                        && (index < 0 || index as u64 >= *len)
                    {
                        self.push_error(
                            indices[0].span,
                            "S06",
                            format!("fixed-array index {index} is out of bounds for length {len}"),
                        );
                    }
                    if let (ExprKind::Literal(Literal::Bytes(bytes)), Some(first_eval)) =
                        (&object.node, idx_evals.first())
                        && let Some(ConstValue::Int(index)) = first_eval.const_value
                        && (index < 0 || index as usize >= bytes.len())
                    {
                        self.push_error(
                            indices[0].span,
                            "S06",
                            format!(
                                "bytes index {index} is out of bounds for length {}",
                                bytes.len()
                            ),
                        );
                    }

                    if matches!(
                        &object_value_ty,
                        Some(TypeKind::Array { .. } | TypeKind::Slice { .. } | TypeKind::Bytes)
                    ) {
                        self.require_language_panic();
                    }

                    if let Some(first_eval) = idx_evals.first()
                        && let Some(idx_ty) = &first_eval.ty
                        && !matches!(
                            idx_ty,
                            TypeKind::Int8
                                | TypeKind::Int16
                                | TypeKind::Int32
                                | TypeKind::Int64
                                | TypeKind::Uint8
                                | TypeKind::Uint16
                                | TypeKind::Uint32
                                | TypeKind::Uint64
                                | TypeKind::Isize
                                | TypeKind::Usize
                                | TypeKind::Error
                        )
                    {
                        self.push_error(
                            indices[0].span,
                            "S06",
                            format!("array index must be an integer, got {}", idx_ty),
                        );
                    }
                    match &object_value_ty {
                        Some(TypeKind::Array { elem_ty, .. }) => Some(elem_ty.node.clone()),
                        Some(TypeKind::Slice { elem_ty }) => Some(elem_ty.node.clone()),
                        Some(TypeKind::FlexibleArray { elem_ty }) => {
                            if self.unsafe_depth == 0 {
                                self.push_error(
                                    expr.span,
                                    "S11",
                                    "accessing a flexible array member requires unsafe context"
                                        .to_string(),
                                );
                            }
                            Some(elem_ty.node.clone())
                        }
                        Some(TypeKind::Bytes) => Some(TypeKind::Uint8),
                        Some(ty)
                            if Self::is_integer(ty)
                                || Self::is_float(ty)
                                || matches!(ty, TypeKind::Bool | TypeKind::Str) =>
                        {
                            // `str[i]` is the prelude's `str.index`; without
                            // it nothing defines indexing for these types.
                            let hint = self.prelude_hint(ty);
                            self.push_error(expr.span, "S04", format!("`{ty}` cannot be indexed{hint}"));
                            None
                        }
                        // A struct or enum without `impl Index` defines no
                        // `[]`: it was typed unknown and read garbage
                        // (`b[0]` of a `Box[[str; 2]]`, plan C20cy).
                        // `Array` is indexed by code generation itself
                        // (`Array.index` / `Array.set`).
                        Some(ty @ TypeKind::Named { name, .. })
                            if name != "Array"
                                && (self.struct_defs.contains_key(name.as_str()) || self.enums.contains_key(name.as_str())) =>
                        {
                            self.push_error(
                                expr.span,
                                "S04",
                                format!("`{ty}` cannot be indexed: it does not implement `Index`"),
                            );
                            None
                        }
                        Some(ty)
                            if !matches!(ty, TypeKind::Named { .. } | TypeKind::RawPtr { .. } | TypeKind::Error)
                                // `id[i64]` as a value is reported as such.
                                && !self.errors.iter().any(|error| error.span == object.span) =>
                        {
                            self.push_error(expr.span, "S04", format!("`{ty}` cannot be indexed"));
                            None
                        }
                        _ => None,
                    }
                };
                // An element `&T!` reached through a shared reference or a
                // slice (`a[0]` with `a: &[&T!; 1]`) is shared (plan C20dg).
                let elem_ty = match elem_ty {
                    Some(TypeKind::MutRef { inner })
                        if !self.is_str_pointee(&inner.node)
                            && obj_eval.ty.as_ref().is_some_and(|ty| self.reference_chain_has_shared_level(ty))
                            || self.place_reached_through_shared_reference(object) =>
                    {
                        shared_exclusive_read = self.pointee_may_be_str_view(&inner.node);
                        Some(TypeKind::Ref { inner })
                    }
                    other => other,
                };
                ExprEval {
                    ty: elem_ty,
                    const_value: None,
                }
            }

            ExprKind::Try { expr: inner } => self.type_check_try_expr(expr, inner, reachable),

            ExprKind::Closure { params, body, .. } => {
                return self.type_check_closure_expr(expr, params, body, reachable, None);
            }
        };

        self.initialization_condition =
            initialization_condition.map(|condition| (expr.span, condition));
        self.reject_nested_owned_function_expression(expr, &result);
        // `-2147483648` is an `i32`, `1 << 40` an `i64`: literals are
        // computed exactly (D-022), also where a step needs more than 64 bits
        // (`18446744073709551615 * 2 / 2`).
        let mut result = result;
        if matches!(&expr.node, ExprKind::Unary { op: UnaryOpKind::Neg, .. } | ExprKind::Binary { .. })
            && result.ty.as_ref().is_some_and(Self::is_integer)
            && crate::evaluation::is_integer_literal_expression(expr)
        {
            self.forget_wide_constants(expr.span);
            // `**` is typed by its base (D-016), arithmetic on it is exact.
            let power = matches!(&expr.node, ExprKind::Binary { op: BinOpKind::Pow, .. });
            let exact = if power {
                crate::evaluation::integer_literal_value(expr)
            } else {
                crate::evaluation::literal_operand_value(expr)
            };
            if let Some(value) = exact {
                match Self::literal_integer_type(value) {
                    Some(ty) => result.ty = Some(ty),
                    None => self.wide_constants.push((expr.span, Some(value))),
                }
                result.const_value = Some(ConstValue::Int(value as i64));
            } else if crate::evaluation::integer_literal_is_unrepresentable(expr) {
                self.wide_constants.push((expr.span, None));
            }
        }
        // Two literals compare by their exact values: read as an `i64`,
        // `18446744073709551615` was less than 1.
        if let ExprKind::Binary { left, op, right } = &expr.node
            && let Some(ordering) = crate::evaluation::compare_literals(left, right)
            && let Some(holds) = match op {
                BinOpKind::Lt => Some(ordering.is_lt()),
                BinOpKind::Gt => Some(ordering.is_gt()),
                BinOpKind::LtEq => Some(ordering.is_le()),
                BinOpKind::GtEq => Some(ordering.is_ge()),
                BinOpKind::EqEq => Some(ordering.is_eq()),
                BinOpKind::NotEq => Some(ordering.is_ne()),
                _ => None,
            }
        {
            result.const_value = Some(ConstValue::Bool(holds));
        }
        self.annotate_expr(expr, &result, reachable, resolved_method);
        if shared_exclusive_read && let Some(annotation) = self.annotated_exprs.last_mut() {
            annotation.shared_exclusive_read = true;
        }
        if let Some(inferred) = inferred_type_args
            && let Some(annotation) = self.annotated_exprs.last_mut()
        {
            annotation.inferred_type_args = inferred;
        }
        result
    }

    /// A `&Concrete` argument converted to `&dyn Trait` borrows through a
    /// trait object released at the end of the full expression. Views the
    /// callee derives through it point into the caller's value, which lives
    /// on; only a `&dyn` (the block's address) in the result could dangle.
    fn finish_borrowed_dyn_arguments(&mut self, call: &Expr, result: &ExprEval) {
        let inside = |span: &Span| span.start >= call.span.start && span.end <= call.span.end;
        let finished: Vec<Span> = self.borrowed_dyn_arguments.iter().copied().filter(inside).collect();
        if finished.is_empty() {
            return;
        }
        self.borrowed_dyn_arguments.retain(|span| !inside(span));
        if let Some(ty) = &result.ty
            && self.may_hold_dyn_reference(ty, 0)
        {
            self.push_error(
                finished[0],
                "S10",
                "a reference converted to `&dyn` here lives only for this call, but the call's result may contain a `&dyn` into it; pass a `dyn` value or a `&dyn` that outlives the result"
                    .to_string(),
            );
        }
    }

    /// Whether a value of `ty` may contain a `&dyn` / `&dyn!` reference
    /// (directly or in type arguments such as `Option[&dyn T]`); unknown
    /// shapes count as may.
    fn may_hold_dyn_reference(&self, ty: &TypeKind, depth: usize) -> bool {
        if depth > 16 {
            return true;
        }
        match self.resolve_type_aliases(ty) {
            TypeKind::Ref { inner } | TypeKind::MutRef { inner } => {
                match self.resolve_type_aliases(&inner.node) {
                    TypeKind::Dyn { .. } | TypeKind::Error => true,
                    other => self.may_hold_dyn_reference(&other, depth + 1),
                }
            }
            TypeKind::Named { type_args, .. } => type_args
                .iter()
                .any(|argument| self.may_hold_dyn_reference(&argument.node, depth + 1)),
            TypeKind::Array { elem_ty, .. }
            | TypeKind::Slice { elem_ty }
            | TypeKind::FlexibleArray { elem_ty } => {
                self.may_hold_dyn_reference(&elem_ty.node, depth + 1)
            }
            TypeKind::Error => true,
            _ => false,
        }
    }

    /// `qo f(args)` runs `f` on another stack, so its arguments must not
    /// borrow (expressions.md, "qo"): the qoroutine would borrow its own copy
    /// of the variable and a write through `&x!` would be lost, or a view
    /// would outlive its owner. String literals are static and allowed.
    fn reject_borrowed_qo_arguments(&mut self, body: &Expr) {
        let ExprKind::Call { args, .. } = &body.node else {
            return;
        };
        for arg in args {
            if matches!(arg.node, ExprKind::Literal(Literal::String(_))) {
                continue;
            }
            // A bound argument was checked where it is bound (`parse_qo`).
            if matches!(&arg.node, ExprKind::Ident(name) if crate::parser::ast::is_qo_argument_name(name)) {
                continue;
            }
            let Some(ty) = self.assignment_operand_type(arg) else {
                continue;
            };
            self.check_qo_argument_value(arg.span, &ty);
        }
    }

    /// The `qo` argument rules for a value of type `ty` at `span`; false when
    /// an error was reported.
    fn check_qo_argument_value(&mut self, span: Span, ty: &TypeKind) -> bool {
        let resolved = self.resolve_type_aliases(ty);
        if matches!(resolved, TypeKind::Error) {
            return true;
        }
        let borrowed = matches!(resolved, TypeKind::Ref { .. } | TypeKind::MutRef { .. } | TypeKind::Str);
        if borrowed {
            self.push_error(
                span,
                "S10",
                "a `qo` argument cannot be a reference or a string view; pass an owned value".to_string(),
            );
            false
        } else if !self.is_transferable_type(ty)
            // A bare raw pointer may be handed over: using it on the other
            // side takes `unsafe` code there.
            && !matches!(resolved, TypeKind::RawPtr { .. })
        {
            // A qoroutine may run on another worker thread (D-036).
            self.push_error(
                span,
                "S10",
                format!("a `qo` argument must be transferable to another thread; `{ty}` is not (trait objects, raw pointers and `@thread_local` types stay on their thread)"),
            );
            false
        } else {
            true
        }
    }

    /// A `qo` argument bound before the spawn (`parse_qo`), of type `ty`,
    /// for `parameter`. Like an ordinary call, a reference to a number or a
    /// `bool` of the parameter's own runtime shape is read for a value
    /// parameter (`qo work(get(&p))`), and the binding copies it; any other
    /// reference is refused. A value whose type still has holes for the
    /// callee's type parameters (`None`, `Ok(n)`) is checked once the call
    /// infers them (`check_inferred_qo_arguments`). False when an error was
    /// reported.
    fn check_qo_argument(&mut self, span: Span, ty: &TypeKind, parameter: Option<&QoParameter>) -> bool {
        let resolved = self.resolve_type_aliases(ty);
        match &resolved {
            TypeKind::Ref { inner } | TypeKind::MutRef { inner } => {
                if let Some(QoParameter::Declared(expected)) = parameter {
                    let expected = self.resolve_type_aliases(expected);
                    if (Self::is_integer(&expected) || Self::is_float(&expected) || matches!(expected, TypeKind::Bool))
                        && self.types_have_same_runtime_shape(&expected, &inner.node)
                    {
                        return self.check_qo_argument_value(span, &inner.node);
                    }
                }
                self.check_qo_argument_value(span, &resolved)
            }
            _ if matches!(parameter, Some(QoParameter::Generic(_))) && type_contains_error(&resolved) => true,
            _ => self.check_qo_argument_value(span, &resolved),
        }
    }

    /// The `qo` argument rules for hidden arguments whose bound type still
    /// had holes (`check_qo_argument`), on the parameter type the call to
    /// `name` inferred (`qo pick(None, k())` passes an `Option[i64]`).
    fn check_inferred_qo_arguments(
        &mut self,
        name: &str,
        sym: &Symbol,
        args: &[Expr],
        named_args: &[(String, Expr)],
        arg_evals: &[ExprEval],
        type_args: &[Type],
    ) {
        if sym.generic_params.is_empty() || sym.generic_params.len() != type_args.len() {
            return;
        }
        let substitution: HashMap<String, TypeKind> = sym
            .generic_params
            .iter()
            .cloned()
            .zip(type_args.iter().map(|argument| argument.node.clone()))
            .collect();
        let names = self.fn_param_names.get(name).cloned().unwrap_or_default();
        let receiver_offset = sym.params.len().saturating_sub(names.len());
        let positional = args.iter().enumerate().map(|(index, arg)| (Some(index), arg));
        let named = named_args.iter().map(|(parameter, value)| {
            (names.iter().position(|candidate| candidate == parameter).map(|position| position + receiver_offset), value)
        });
        for (index, (slot, arg)) in positional.chain(named).enumerate() {
            let ExprKind::Ident(hidden) = &arg.node else {
                continue;
            };
            let (Some(slot), Some(span)) = (slot, self.qo_argument_spans.get(hidden).copied()) else {
                continue;
            };
            // A refused argument is bound as a bare error value: its error
            // is reported already.
            if !crate::parser::ast::is_qo_argument_name(hidden)
                || !arg_evals
                    .get(index)
                    .and_then(|eval| eval.ty.as_ref())
                    .is_some_and(|ty| type_contains_error(ty) && !matches!(self.resolve_type_aliases(ty), TypeKind::Error))
            {
                continue;
            }
            let Some(parameter) = sym.params.get(slot) else {
                continue;
            };
            let parameter = self.resolve_type_aliases(&substitute_type_kind(parameter, &substitution));
            if !type_contains_error(&parameter) {
                self.check_qo_argument_value(span, &parameter);
            }
        }
    }

    /// The parameter that the hidden `qo` argument `name` is passed to in
    /// the spawn under `body` (`parse_qo`), when it is known: not a variadic
    /// tail.
    fn qo_argument_parameter_type(&self, body: &Expr, name: &str) -> Option<QoParameter> {
        let (param, generic) = self.qo_argument_parameter(body, name)?;
        if !self.mentions_type_parameter(&param, &generic) {
            return Some(QoParameter::Declared(param));
        }
        // A hint for the argument: the callee's type parameters are left
        // open (`Result[T, String]` types `Ok(k())`).
        let open: HashMap<String, TypeKind> = generic.iter().map(|param| (param.clone(), TypeKind::Error)).collect();
        Some(QoParameter::Generic(substitute_type_kind(&param, &open)))
    }

    /// The hidden `qo` arguments bound by the chain of `match`es at `outer`
    /// (`parse_qo`), when one of them is a closure literal for a parameter
    /// that mentions the callee's type parameters: as in an ordinary call
    /// (`type_check_generic_closure_arguments`), the others are checked
    /// first and infer them, then each closure against its parameter with
    /// them substituted (`qo apply(|x| x + 1, k())`). The arguments are
    /// still evaluated in order; only their checking is reordered.
    fn prepare_qo_arguments(&mut self, outer: &Expr, reachable: bool) {
        let mut chain: Vec<(&String, &Expr)> = Vec::new();
        let mut cursor = outer;
        while let ExprKind::Match { scrutinee, arms } = &cursor.node
            && let [arm] = arms.as_slice()
            && let PatternKind::Bind(name) = &arm.pattern.node
            && crate::parser::ast::is_qo_argument_name(name)
        {
            chain.push((name, scrutinee.as_ref()));
            cursor = &arm.expr;
        }
        let closure = |expr: &Expr| {
            let mut inner = &expr.node;
            while let ExprKind::Group(group) = inner {
                inner = &group.node;
            }
            matches!(inner, ExprKind::Closure { .. })
        };
        let parameters: Vec<Option<(TypeKind, Vec<String>)>> =
            chain.iter().map(|(name, _)| self.qo_argument_parameter(outer, name)).collect();
        let generic_closure = chain.iter().zip(&parameters).any(|((_, scrutinee), parameter)| {
            closure(scrutinee)
                && parameter.as_ref().is_some_and(|(param, generic)| self.mentions_type_parameter(param, generic))
        });
        if !generic_closure {
            return;
        }
        let mut substitution = HashMap::new();
        for ((name, scrutinee), parameter) in chain.iter().zip(&parameters) {
            if closure(scrutinee) {
                continue;
            }
            let expected = match self.qo_argument_parameter_type(outer, name) {
                Some(QoParameter::Declared(expected) | QoParameter::Generic(expected)) => Some(expected),
                None => None,
            };
            let eval = self.type_check_expr_expected(scrutinee, reachable, expected.as_ref());
            if let (Some((param, generic)), Some(actual)) = (parameter, eval.ty.as_ref()) {
                self.infer_call_subst(param, actual, generic, &mut substitution);
            }
            self.qo_prechecked_arguments.insert((scrutinee.span.start, scrutinee.span.end), eval);
        }
        for ((_, scrutinee), parameter) in chain.iter().zip(&parameters) {
            if closure(scrutinee) {
                let expected = parameter
                    .as_ref()
                    .map(|(param, generic)| contextual_call_parameter(param, generic, &substitution));
                self.qo_closure_arguments.insert((scrutinee.span.start, scrutinee.span.end), expected);
            }
        }
    }

    /// The declared type of the parameter the hidden `qo` argument `name` is
    /// passed to in the spawn under `body`, with the callee's type
    /// parameters (empty for a local `fn` value).
    fn qo_argument_parameter(&self, body: &Expr, name: &str) -> Option<(TypeKind, Vec<String>)> {
        let mut expr = body;
        loop {
            match &expr.node {
                ExprKind::Match { arms, .. } if arms.len() == 1 => expr = &arms[0].expr,
                ExprKind::Call { callee, args, .. }
                    if matches!(&callee.node, ExprKind::Ident(spawn) if spawn == "__qo_spawn") =>
                {
                    let ExprKind::Closure { body, .. } = &args.first()?.node else {
                        return None;
                    };
                    let ExprKind::Call { callee, args, named_args, .. } = &body.node else {
                        return None;
                    };
                    let ExprKind::Ident(function) = &callee.node else {
                        return None;
                    };
                    let hidden = |arg: &Expr| matches!(&arg.node, ExprKind::Ident(arg_name) if arg_name == name);
                    let local = self
                        .resolve_symbol(function)
                        .filter(|symbol| matches!(symbol.kind, SymbolKind::Variable { .. } | SymbolKind::Parameter));
                    let (params, names, generic, variadic) = match local {
                        // A local `fn` value: its declared parameter types.
                        Some(symbol) => match symbol.ty.as_ref().map(|ty| self.resolve_type_aliases(ty)) {
                            Some(TypeKind::Fn { params, .. }) => {
                                (params.into_iter().map(|param| param.node).collect::<Vec<_>>(), None, Vec::new(), false)
                            }
                            _ => return None,
                        },
                        None => {
                            let resolved = self.resolve_bare_fn_name(function)?;
                            let symbol = self.resolve_symbol(&resolved)?;
                            (
                                symbol.params.clone(),
                                self.fn_param_names.get(&resolved).cloned(),
                                symbol.generic_params.clone(),
                                symbol.variadic,
                            )
                        }
                    };
                    let position = match args.iter().position(hidden) {
                        Some(position) if variadic && position + 1 >= params.len() => return None,
                        Some(position) => position,
                        None => {
                            let (param_name, _) = named_args.iter().find(|(_, value)| hidden(value))?;
                            names?.iter().position(|candidate| candidate == param_name)?
                        }
                    };
                    return Some((params.get(position)?.clone(), generic));
                }
                _ => return None,
            }
        }
    }

    fn type_check_try_expr(&mut self, expr: &Expr, inner: &Expr, reachable: bool) -> ExprEval {
        let context = self.try_operand_context(inner);
        let inner_eval = match &context {
            Some(context) => self.type_check_expr_expected(inner, reachable, Some(context)),
            None => self.type_check_part(inner, reachable, None),
        };
        let operand = inner_eval
            .ty
            .as_ref()
            .map(|ty| self.resolve_type_aliases(ty));
        let (wrapper, type_args) = match &operand {
            Some(TypeKind::Named { name, type_args })
                if ((name == "Result" && type_args.len() == 2)
                    || (name == "Option" && type_args.len() == 1))
                    && !(self.is_contextless_sum_constructor(inner)
                        && type_args.iter().any(|arg| type_contains_error(&arg.node))) =>
            {
                (name, type_args)
            }
            Some(TypeKind::Error) => return inner_eval,
            _ => {
                self.push_error(
                    expr.span,
                    "S14",
                    format!(
                        "`?` operator requires a known Result[T, E] or Option[T] operand, got {}",
                        operand
                            .as_ref()
                            .map_or_else(|| "an unknown type".to_string(), ToString::to_string)
                    ),
                );
                return ExprEval {
                    ty: Some(TypeKind::Error),
                    const_value: None,
                };
            }
        };
        let target = self
            .current_return_type
            .as_ref()
            .map(|ty| self.resolve_type_aliases(ty));
        match &target {
            Some(TypeKind::Named { name, type_args: target_args })
                if name == wrapper && target_args.len() == type_args.len() =>
            {
                // Failure lowering copies the payload unchanged. Assignment
                // compatibility permits conversions which are not emitted here.
                if wrapper == "Result"
                    && !(self.types_have_same_runtime_shape(&target_args[1].node, &type_args[1].node)
                        && self.types_have_same_runtime_shape(&type_args[1].node, &target_args[1].node))
                {
                    self.push_error(
                        expr.span,
                        "S14",
                        format!(
                            "`?` cannot propagate error type {} into {}; error types must match without conversion",
                            type_args[1].node, target_args[1].node
                        ),
                    );
                }
            }
            _ => self.push_error(
                expr.span,
                "S14",
                format!(
                    "`?` on {wrapper} requires an enclosing function or explicitly typed closure returning {wrapper}; current return type is {}",
                    target.as_ref().map_or_else(|| "unavailable".to_string(), ToString::to_string)
                ),
            ),
        }
        ExprEval {
            ty: Some(type_args[0].node.clone()),
            const_value: None,
        }
    }

    /// Whether `==` on `ty` would compare aggregate handle addresses: declared
    /// struct/enum types (including Option/Result), but not checked strings
    /// or generic parameters, which are validated per specialization.
    fn equality_compares_handles(&self, ty: &TypeKind) -> bool {
        let resolved = self.resolve_type_aliases(ty);
        let TypeKind::Named { name, .. } = &resolved else {
            return false;
        };
        !self.is_checked_string(&resolved)
            && self.is_declared_type_name(name)
            && (self.struct_defs.contains_key(name) || self.enums.contains_key(name))
    }

    pub(super) fn is_module_import_receiver(&self, object: &Expr) -> bool {
        let Some((base, _)) = Self::extract_field_chain(object) else {
            return false;
        };
        // An imported type name is a static-method namespace, not a module
        // namespace. Treating it as a module made `Map.new()` and equivalent
        // imported constructors fail before static method resolution.
        if self.struct_defs.contains_key(&base) {
            return false;
        }
        // A namespaced source file may call its own top-level functions through
        // its module name (`thread.thread_spawn()`). This is not an import, but
        // it resolves to the same mangled symbol and must not be rejected merely
        // because a module never imports itself.
        if self.is_local_binding(&base) {
            return false;
        }
        if self.current_module_path.as_deref() == Some(base.as_str()) {
            return true;
        }
        self.resolve_symbol(&base).is_some_and(|sym| sym.is_import)
    }

    /// Locals and parameters shadow module namespaces, including the current
    /// module's own name (`const time = ...; time.method()` inside `time`).
    pub(super) fn is_local_binding(&self, name: &str) -> bool {
        self.scopes.iter().skip(1).any(|scope| scope.contains_key(name))
    }

    /// Resolve a bare function name used in the current function body.
    /// If the current module is namespaced, prefer the module-qualified name
    /// (`bar.foo`) when it exists. Import aliases are followed through to the
    /// actual mangled target so codegen can use the real function name. Returns
    /// `None` if the name is shadowed by a local variable/parameter or does not
    /// name a function.
    pub(super) fn resolve_bare_fn_name(&self, name: &str) -> Option<String> {
        // Check local scopes (skip the global scope at index 0) for non-function
        // shadowing. If a local variable or parameter uses this name, the identifier
        // refers to that local, not a top-level function.
        for scope in self.scopes.iter().skip(1).rev() {
            if let Some(sym) = scope.get(name)
                && !matches!(sym.kind, SymbolKind::Function)
            {
                return None;
            }
        }

        if let Some(module) = &self.current_module_path {
            let qualified = format!("{}.{}", module, name);
            if let Some(sym) = self.resolve_symbol(&qualified)
                && matches!(sym.kind, SymbolKind::Function)
            {
                return Some(qualified);
            }
        }

        if let Some(sym) = self.resolve_symbol(name)
            && matches!(sym.kind, SymbolKind::Function)
        {
            // Import aliases: follow to the mangled target name.
            if sym.is_import
                && let Some(path) = &sym.import_path
                && let Some(mangled) = super::declare::mangle_import_path(path)
                && self.resolve_symbol(&mangled).is_some()
            {
                return Some(mangled);
            }
            return Some(name.to_string());
        }

        None
    }

    /// The declared name of the module-level const that `name` refers to:
    /// a local shadows it; inside a module its own consts come first; an
    /// imported const resolves to its module's declaration.
    pub(super) fn resolve_module_const_name(&self, name: &str) -> Option<String> {
        for scope in self.scopes.iter().skip(1).rev() {
            if scope.contains_key(name) {
                return None;
            }
        }
        let is_const = |symbol: &Symbol| symbol.attributes.iter().any(|a| a == "module_const");
        if let Some(module) = &self.current_module_path {
            let qualified = format!("{}.{}", module, name);
            if self.resolve_symbol(&qualified).is_some_and(|symbol| is_const(&symbol)) {
                return Some(qualified);
            }
        }
        let symbol = self.resolve_symbol(name)?;
        if is_const(&symbol) {
            return Some(name.to_string());
        }
        if symbol.is_import
            && let Some(path) = symbol.import_path.as_deref()
            && let Some(mangled) = super::declare::mangle_import_path(path)
            && self.resolve_symbol(&mangled).is_some_and(|target| is_const(&target))
        {
            return Some(mangled);
        }
        None
    }

    pub(super) fn resolve_bare_foreign_global_name(&self, name: &str) -> Option<String> {
        for scope in self.scopes.iter().skip(1).rev() {
            if scope.contains_key(name) {
                return None;
            }
        }
        if let Some(module) = &self.current_module_path {
            let qualified = format!("{}.{}", module, name);
            if self.foreign_globals.contains_key(&qualified) {
                return Some(qualified);
            }
        }
        let symbol = self.resolve_symbol(name)?;
        if symbol
            .attributes
            .iter()
            .any(|attribute| attribute == "foreign_global")
        {
            if symbol.is_import
                && let Some(path) = symbol.import_path.as_deref()
                && let Some(mangled) = super::declare::mangle_import_path(path)
                && self.foreign_globals.contains_key(&mangled)
            {
                return Some(mangled);
            }
            if self.foreign_globals.contains_key(name) {
                return Some(name.to_string());
            }
        }
        None
    }

    /// Resolve a module-qualified method call like `bar.foo()` or `std.write()`.
    /// The object chain identifies the imported module namespace; the method is
    /// resolved as `<module_file>.<method>` where `<module_file>` is the last
    /// segment of the chain or the last segment of the import path (i.e. the
    /// actual source file module).
    /// A function without `pub` is private to its file, also when reached
    /// through a module path (`store.hidden()`), as for imports.
    fn check_module_function_visibility(&mut self, sym: &Symbol, name: &str, span: Span) {
        if matches!(sym.kind, SymbolKind::Function)
            && !sym.public
            && !self.same_source_file(sym.span, span)
        {
            self.push_error(
                span,
                "S04",
                format!("function `{name}` is private to its module"),
            );
        }
    }

    pub(super) fn resolve_module_method(&self, object: &Expr, method: &str) -> Option<String> {
        let (base, path) = Self::extract_field_chain(object)?;
        if self.is_local_binding(&base) {
            return None;
        }
        if self.current_module_path.as_deref() == Some(base.as_str()) && path.is_empty() {
            return Some(format!("{}.{}", base, method));
        }
        let sym = self.resolve_symbol(&base)?;
        if !sym.is_import {
            return None;
        }
        let import_base = sym.import_path.as_deref().unwrap_or(&base);
        let segments: Vec<&str> = import_base.split('.').collect();
        let module_file = if let Some(last) = path.last() {
            // Multi-level chain like `std.core.write()` → file module is the last
            // object-chain segment (`core`).
            last.as_str()
        } else {
            // Single-level like `bar.foo()` → file module is the last segment of
            // the import path (`bar` from `bar` or `foo.bar`).
            segments.last().copied().unwrap_or(&base)
        };
        let resolved = format!("{}.{}", module_file, method);
        if let Some(symbol) = self.resolve_symbol(&resolved) {
            // A function the module re-exports with `pub import` is called
            // where it is defined.
            if symbol.is_import
                && matches!(symbol.kind, SymbolKind::Function)
                && let Some(real) = symbol.import_path
            {
                return Some(super::declare::mangle_import_path(&real).unwrap_or(real));
            }
            return Some(resolved);
        }

        // A package's entry file may be imported through its file path from
        // within the package (for example `std.core`), while its declarations
        // use the package-root namespace (`std`). Fall back to that root when
        // the file-qualified name is absent; external modules keep the
        // file-qualified name above.
        let package_root = segments.first().copied().unwrap_or(&base);
        let package_resolved = format!("{}.{}", package_root, method);
        if self.resolve_symbol(&package_resolved).is_some() {
            return Some(package_resolved);
        }
        Some(resolved)
    }

    /// Evaluate source arguments in written order, named ones included, as
    /// code generation runs them (asks.txt В57 -> А, plan C20dz): definite
    /// initialization follows the same order. Each named argument is still
    /// checked against the parameter it names.
    fn type_check_call_arguments(
        &mut self,
        args: &[Expr],
        named_args: &[(String, Expr)],
        reachable: bool,
        signature: Option<(&[TypeKind], &[String])>,
        callee: Option<&str>,
    ) -> Vec<ExprEval> {
        // A formatting tail (`...args: Display`) takes each value as it is and
        // formats it, so its element type is not a context for the argument
        // (`println("{}", match o { Some(x): x, None: 0 })` is an `i32`).
        let format_tail = callee
            .and_then(|name| self.resolve_symbol(name))
            .filter(|symbol| symbol.attributes.iter().any(|attribute| attribute == "str_variadic"))
            // The signature of a method call has no receiver.
            .and(signature)
            .map(|(params, _)| params.len().saturating_sub(1));
        let mut result = Vec::with_capacity(args.len() + named_args.len());
        for (index, arg) in args.iter().enumerate() {
            let expected = signature
                .filter(|_| format_tail.is_none_or(|tail| index < tail))
                .and_then(|(params, _)| params.get(index).or_else(|| params.last()));
            let slot = signature.map(|(params, _)| (index.min(params.len().saturating_sub(1)), params.len()));
            result.push(self.type_check_argument(arg, reachable, expected, slot, callee));
        }
        let receiver_offset = signature
            .map_or(0, |(params, names)| params.len().saturating_sub(names.len()));
        for (name, arg) in named_args {
            let slot = signature
                .and_then(|(_, names)| names.iter().position(|parameter| parameter == name))
                .map(|position| position + receiver_offset);
            let expected = slot
                .filter(|slot| format_tail.is_none_or(|tail| *slot < tail))
                .and_then(|slot| signature?.0.get(slot));
            let slot = slot.zip(signature.map(|(params, _)| params.len()));
            result.push(self.type_check_argument(arg, reachable, expected, slot, callee));
        }
        result
    }

    /// One argument of a call. The type expected of the call is not its
    /// arguments': one whose parameter is still open sees that parameter as
    /// the call's result would bind it (`const a: Array[i64] = id(Array.new())`),
    /// or nothing (`ret size(Option.Some(name))` in a function returning
    /// `Option[i64]`: plan C20hn). `slot` is its position among how many
    /// parameters, without the receiver.
    fn type_check_argument(
        &mut self,
        arg: &Expr,
        reachable: bool,
        expected: Option<&TypeKind>,
        slot: Option<(usize, usize)>,
        callee: Option<&str>,
    ) -> ExprEval {
        // An `if` or `match` for an `Option[T]` whose `T` this argument is to
        // tell has its arms' own type (`has(if c { some(1) } else { some(2) })`).
        let chosen = matches!(strip_expr_groups(arg).node, ExprKind::Match { .. });
        if chosen
            && let (Some(expected), Some(callee)) = (expected, callee)
            && !matches!(expected, TypeKind::Error)
            && (type_contains_error(expected) || type_mentions_any(expected, &self.generic_params_for_function(callee)))
        {
            return self.type_check_part(arg, reachable, None);
        }
        if expected.is_some_and(|ty| !matches!(ty, TypeKind::Error)) {
            return self.type_check_expr_expected(arg, reachable, expected);
        }
        if slot.is_none() {
            return self.type_check_part(arg, reachable, None);
        }
        let context = slot
            .and_then(|(index, count)| {
                let callee = callee?;
                let symbol = self.resolve_symbol(callee)?;
                if let Some(constructor) = builtin_constructor_kind(callee, &symbol) {
                    return self.expected_payload(constructor);
                }
                expected?;
                let binders = self.generic_params_for_function(callee);
                let parameter = symbol.params.get(symbol.params.len().checked_sub(count)? + index)?;
                self.type_bound_by_result(parameter, symbol.ty.as_ref()?, &binders)
            });
        // A bare `None` has no payload to infer the parameter from.
        let none = matches!(&arg.node, ExprKind::Ident(name) if name == "None");
        let known = if none { Some(context.clone().unwrap_or(TypeKind::Void)) } else { expected.cloned() };
        self.contextual_expected_types.push_part(context, slot.is_some_and(|(_, count)| count > 1));
        let eval = self.type_check_expr_expected(arg, reachable, known.as_ref());
        self.contextual_expected_types.pop();
        eval
    }

    /// Type a part of an expression whose own type is not the one expected
    /// of the whole (`gt(w).a`, `a[f(w)]`, `f(w) == 5`, `"{f(w)}"`): the
    /// part sees `context` instead, or nothing (plan C20hn).
    fn type_check_part(&mut self, part: &Expr, reachable: bool, context: Option<TypeKind>) -> ExprEval {
        self.contextual_expected_types.push_part(context, false);
        let eval = self.type_check_expr(part, reachable);
        self.contextual_expected_types.pop();
        eval
    }

    /// Type an expression of which the expressions around it say nothing: a
    /// `match` scrutinee, a field whose type is still open.
    fn type_check_apart(&mut self, expr: &Expr, reachable: bool) -> ExprEval {
        self.type_check_part(expr, reachable, Some(TypeKind::Void))
    }

    /// What the type expected of an arithmetic or unary expression says of
    /// its operand: the same type for a nested operation or a value built
    /// as that type (`Bag.new() + other`), otherwise nothing, since a user
    /// operator takes operands of any type (`2.0 * vector`).
    fn operand_context(&self, operand: &Expr) -> Option<TypeKind> {
        let expected = self.known_expected_type()?;
        let operand = strip_expr_groups(operand);
        let same = match &operand.node {
            ExprKind::Unary { op: UnaryOpKind::Neg | UnaryOpKind::Not, .. } | ExprKind::Binary { .. } => true,
            _ => self.builds(operand, expected),
        };
        same.then(|| expected.clone())
    }

    /// The type expected of this expression, unless nothing says it.
    fn known_expected_type(&self) -> Option<&TypeKind> {
        self.contextual_expected_types.last().filter(|ty| !matches!(ty, TypeKind::Void))
    }

    /// Whether `expr` builds a value of the generic type `ty`, as far as its
    /// form tells (`Array.new()` for an `Array[u8]`).
    fn builds(&self, expr: &Expr, ty: &TypeKind) -> bool {
        self.constructed_type(expr).is_some_and(|built| {
            matches!(self.resolve_type_aliases(ty), TypeKind::Named { name, .. }
                if name.rsplit('.').next() == built.rsplit('.').next())
        })
    }

    /// What the type expected of `operand?` says of the operand: its enum
    /// with that payload (`const a: Array[i64] = Some(Array.new())?`).
    fn try_operand_context(&self, operand: &Expr) -> Option<TypeKind> {
        let expected = self.known_expected_type()?;
        let argument = |ty: TypeKind| Spanned::new(ty, operand.span);
        match self.constructed_type(operand).as_deref() {
            Some("Option") => {
                Some(TypeKind::Named { name: "Option".to_string(), type_args: vec![argument(expected.clone())] })
            }
            Some("Result") => Some(TypeKind::Named {
                name: "Result".to_string(),
                type_args: vec![argument(expected.clone()), argument(TypeKind::Error)],
            }),
            _ => None,
        }
    }

    /// The payload of `Some(..)`, `Ok(..)` or `Err(..)` where the type
    /// expected here is its enum.
    fn expected_payload(&self, constructor: &str) -> Option<TypeKind> {
        let TypeKind::Named { name, type_args } =
            self.resolve_type_aliases(self.contextual_expected_types.last()?)
        else {
            return None;
        };
        let index = match (constructor, name.rsplit('.').next()?) {
            ("Some", "Option") | ("Ok", "Result") => 0,
            ("Err", "Result") => 1,
            _ => return None,
        };
        type_args.get(index).map(|argument| argument.node.clone()).filter(|ty| !matches!(ty, TypeKind::Error))
    }

    /// Bind the type parameters of `param` from the argument type `actual`,
    /// both without aliases (`first(p)` of `p: Pair` with `type Pair = [i64;
    /// 2]`, plan C20fu). A binder is no alias, whatever the caller's module
    /// calls by that name (`type T = *u8`).
    fn infer_call_subst(
        &self,
        param: &TypeKind,
        actual: &TypeKind,
        binders: &[String],
        subst: &mut std::collections::HashMap<String, TypeKind>,
    ) {
        let param = self.resolve_type_with_parameters(param, binders, Span::new(0, 0, 0, 0));
        infer_type_subst(&param, &self.resolve_type_aliases(actual), binders, subst);
    }

    /// The type arguments of a module-qualified call of a generic type's
    /// function that its arguments leave open: from the declared type, as
    /// for the unqualified `Type.function` (`const m: util.Bag[i64] =
    /// util.Bag.new()`).
    fn type_args_from_declared_result(
        &self,
        symbol: &Symbol,
        arguments: &[ExprEval],
        all_params: &[String],
        subst: &mut std::collections::HashMap<String, TypeKind>,
    ) {
        let impl_params = self.bind_declared_result(symbol, all_params, subst);
        for (param, eval) in symbol.params.iter().zip(arguments) {
            if let Some(actual) = &eval.ty {
                self.infer_call_subst(param, actual, all_params, subst);
            }
        }
        self.bind_from_nearest_expected(symbol.ty.as_ref(), &impl_params, subst);
    }

    /// Bind the type's own parameters of its function `symbol` from the type
    /// declared for the call; returns those parameters.
    fn bind_declared_result(
        &self,
        symbol: &Symbol,
        all_params: &[String],
        subst: &mut std::collections::HashMap<String, TypeKind>,
    ) -> Vec<String> {
        let impl_params: Vec<String> =
            all_params.iter().take(all_params.len().saturating_sub(symbol.generic_params.len())).cloned().collect();
        if let (Some(expected), Some(result)) = (self.contextual_expected_types.last(), symbol.ty.as_ref()) {
            bind_impl_params_from_result(
                &self.resolve_type_with_parameters(result, all_params, Span::new(0, 0, 0, 0)),
                &self.resolve_type_aliases(expected),
                &impl_params,
                subst,
            );
        }
        impl_params
    }

    /// Bind the parameters of a generic type that a call of its function
    /// leaves open from the type expected of the nearest expression around
    /// it, when that is the type the function returns.
    fn bind_from_nearest_expected(
        &self,
        result: Option<&TypeKind>,
        impl_params: &[String],
        subst: &mut std::collections::HashMap<String, TypeKind>,
    ) {
        let (Some(expected), Some(result)) = (self.contextual_expected_types.nearest(), result) else {
            return;
        };
        let open: Vec<String> = impl_params
            .iter()
            .filter(|param| subst.get(*param).is_none_or(|ty| type_contains_error(&self.resolve_type_aliases(ty))))
            .cloned()
            .collect();
        if open.is_empty() {
            return;
        }
        for param in &open {
            subst.remove(param);
        }
        bind_impl_params_from_result(
            &self.resolve_type_with_parameters(result, impl_params, Span::new(0, 0, 0, 0)),
            &self.resolve_type_aliases(expected),
            &open,
            subst,
        );
    }

    /// `bind_from_nearest_expected` before the arguments of the call are
    /// typed, for the parameters that only arguments telling little stand
    /// for: `[Bag.of(4)][0]` for a `Bag[i64]` is no `Bag[i32]`.
    fn bind_open_arguments(
        &self,
        symbol: &Symbol,
        args: &[Expr],
        named_args: &[(String, Expr)],
        impl_params: &[String],
        subst: &mut std::collections::HashMap<String, TypeKind>,
    ) {
        if !named_args.is_empty() || impl_params.iter().all(|param| subst.contains_key(param)) {
            return;
        }
        let mut guess = subst.clone();
        self.bind_from_nearest_expected(symbol.ty.as_ref(), impl_params, &mut guess);
        let slots: Vec<(&TypeKind, &Expr)> = symbol.params.iter().zip(args).collect();
        self.take_open_guesses(impl_params, &guess, &slots, subst);
    }

    /// Take over the `guess` of a type parameter when every value of a type
    /// naming it leaves that type open.
    fn take_open_guesses(
        &self,
        params: &[String],
        guess: &std::collections::HashMap<String, TypeKind>,
        values: &[(&TypeKind, &Expr)],
        subst: &mut std::collections::HashMap<String, TypeKind>,
    ) {
        for param in params {
            let Some(guessed) = guess.get(param).filter(|_| !subst.contains_key(param)) else {
                continue;
            };
            let named = std::slice::from_ref(param);
            let mut naming = values.iter().filter(|(ty, _)| type_mentions_params(ty, named)).peekable();
            if naming.peek().is_some() && naming.all(|(_, value)| self.leaves_type_open(value, guessed)) {
                subst.insert(param.clone(), guessed.clone());
            }
        }
    }

    /// Whether `value` alone does not tell the type parameter it stands for:
    /// a number literal or a choice of them, when `guessed` is a type of such
    /// numbers, `None`, or a constructor without arguments (`Array.new()`).
    fn leaves_type_open(&self, value: &Expr, guessed: &TypeKind) -> bool {
        let guessed = self.resolve_type_aliases(guessed);
        if Self::is_integer(&guessed) && self.is_untyped_integer(value) {
            return true;
        }
        match &strip_expr_groups(value).node {
            ExprKind::Unary { op: UnaryOpKind::Neg, expr } => {
                matches!(strip_expr_groups(expr).node, ExprKind::Literal(_)) && self.leaves_type_open(expr, &guessed)
            }
            ExprKind::Literal(Literal::Int(_)) => Self::is_integer(&guessed) || Self::is_float(&guessed),
            ExprKind::Literal(Literal::Float(_)) => Self::is_float(&guessed),
            ExprKind::Ident(name) => name == "None",
            ExprKind::MethodCall { type_args, args, named_args, .. } => {
                type_args.is_empty()
                    && args.is_empty()
                    && named_args.is_empty()
                    && self.constructed_receiver_type(value).is_some()
            }
            _ => false,
        }
    }

    /// How little `value` alone tells of the type it stands for: 0 for a value
    /// that has its type, then a float literal, an integer literal, and `None`
    /// or a constructor without arguments (`Array.new()`). An operation, a list
    /// or a sum value of these tells what its best part does.
    fn type_openness(&self, value: &Expr) -> u8 {
        const NOTHING: u8 = 3;
        let best = |values: &mut dyn Iterator<Item = &Expr>| values.map(|value| self.type_openness(value)).min().unwrap_or(NOTHING);
        match &strip_expr_groups(value).node {
            ExprKind::Literal(Literal::Float(_)) => 1,
            ExprKind::Literal(Literal::Int(_)) => 2,
            ExprKind::Unary { op: UnaryOpKind::Neg, expr } => self.type_openness(expr),
            ExprKind::Binary { left, right, .. } => self.type_openness(left).min(self.type_openness(right)),
            ExprKind::Ident(name) if name == "None" && !self.is_local_binding(name) => NOTHING,
            ExprKind::ArrayLit(elements) => best(&mut elements.iter()),
            ExprKind::Call { callee, args, named_args, .. }
                if named_args.is_empty()
                    && matches!(&callee.node, ExprKind::Ident(name) if matches!(name.as_str(), "Some" | "Ok" | "Err")) =>
            {
                best(&mut args.iter())
            }
            ExprKind::MethodCall { type_args, args, named_args, .. }
                if type_args.is_empty()
                    && args.is_empty()
                    && named_args.is_empty()
                    && self.constructed_receiver_type(value).is_some() =>
            {
                NOTHING
            }
            _ => 0,
        }
    }

    /// Whether every number of type `from` is one of the wider type `to`.
    pub(super) fn number_widens(&self, from: &TypeKind, to: &TypeKind) -> bool {
        let (from, to) = (self.resolve_type_aliases(from), self.resolve_type_aliases(to));
        Self::integer_widens(&from, &to) || matches!((&from, &to), (TypeKind::Float32, TypeKind::Float64))
    }

    /// `T` of `T.new()`: the type whose own function `expr` calls.
    pub(super) fn constructed_receiver_type<'e>(&self, expr: &'e Expr) -> Option<&'e str> {
        let ExprKind::MethodCall { object, method, .. } = &strip_expr_groups(expr).node else {
            return None;
        };
        let ExprKind::Ident(name) = &object.node else {
            return None;
        };
        (!self.is_local_binding(name) && self.resolve_symbol(&format!("{name}.{method}")).is_some()).then_some(name)
    }

    /// Every type argument of a module-qualified call of a generic type's
    /// function: the type's own first from the declared result, the rest
    /// from the arguments. None when one stays open.
    fn declared_call_type_args(
        &self,
        symbol: &Symbol,
        arguments: &[ExprEval],
        all_params: &[String],
        span: Span,
    ) -> Option<Vec<Type>> {
        if dispatches_on_arguments(symbol) {
            return None;
        }
        let mut subst = std::collections::HashMap::new();
        self.type_args_from_declared_result(symbol, arguments, all_params, &mut subst);
        all_params
            .iter()
            .map(|param| {
                let bound = subst.get(param)?;
                (!type_contains_error(&self.resolve_type_aliases(bound))).then(|| Spanned::new(bound.clone(), span))
            })
            .collect()
    }

    /// `ty` of a callee with `binders`, when the type expected of its
    /// `result` here determines it.
    fn type_bound_by_result(&self, ty: &TypeKind, result: &TypeKind, binders: &[String]) -> Option<TypeKind> {
        let expected = self.resolve_type_aliases(self.contextual_expected_types.last()?);
        let result = match self.resolve_type_aliases(result) {
            TypeKind::Fn { return_ty, .. } => return_ty.node,
            other => other,
        };
        let mut substitution = std::collections::HashMap::new();
        infer_type_subst(&result, &expected, binders, &mut substitution);
        let open: Vec<String> = binders
            .iter()
            .filter(|binder| !substitution.contains_key(*binder))
            .cloned()
            .collect();
        (!matches!(expected, TypeKind::Void) && !super::type_mentions_params(ty, &open))
            .then(|| substitute_type_kind(ty, &substitution))
    }

    /// The type a method's receiver is built for: the one the method's
    /// result gives it (`const a: Array[i64] = Some(Array.new()).unwrap()`).
    /// A result that does not name the receiver's parameters says nothing
    /// about them (`ret W { v: name }.size()` of a method returning
    /// `W[i64]`: plan C20hn).
    fn constructed_receiver(&self, object: &Expr, method: &str) -> Option<TypeKind> {
        let leaf = |name: &str| name.rsplit('.').next().unwrap_or(name).to_string();
        let built = self.constructed_type(object)?;
        let callee = [format!("{built}.{method}"), format!("{}.{method}", leaf(&built))]
            .into_iter()
            .find(|callee| self.resolve_symbol(callee).is_some())?;
        let symbol = self.resolve_symbol(&callee)?;
        let receiver = match symbol.params.first()? {
            TypeKind::Ref { inner } | TypeKind::MutRef { inner } => &inner.node,
            other => other,
        };
        let binders = self.generic_params_for_function(&callee);
        self.type_bound_by_result(receiver, symbol.ty.as_ref()?, &binders)
    }

    /// The generic type an expression builds, as far as its form tells.
    fn constructed_type(&self, expr: &Expr) -> Option<String> {
        let result_of = |callee: &str| {
            let symbol = self.resolve_symbol(callee)?;
            let result = match self.resolve_type_aliases(symbol.ty.as_ref()?) {
                TypeKind::Fn { return_ty, .. } => return_ty.node,
                other => other,
            };
            matches!(result, TypeKind::Named { .. }).then(|| super::declare::type_kind_base_name(&result))
        };
        match &expr.node {
            ExprKind::Group(inner) => self.constructed_type(inner),
            ExprKind::Ident(name) if name == "None" => Some("Option".to_string()),
            ExprKind::Field { object, name: variant } => match &object.node {
                ExprKind::Ident(name) if self.enums.get(name).is_some_and(|info| info.variants.contains_key(variant)) => {
                    Some(name.clone())
                }
                _ => None,
            },
            ExprKind::StructInit { name, .. } => Some(name.clone()),
            ExprKind::Call { callee, .. } => match &callee.node {
                ExprKind::Ident(name) => match name.as_str() {
                    "Some" => Some("Option".to_string()),
                    "Ok" | "Err" => Some("Result".to_string()),
                    _ => result_of(&self.resolve_bare_fn_name(name)?),
                },
                _ => None,
            },
            ExprKind::MethodCall { object, method, .. } => match &object.node {
                ExprKind::Ident(name) if self.enums.get(name).is_some_and(|info| info.variants.contains_key(method)) => {
                    Some(name.clone())
                }
                ExprKind::Ident(name) => result_of(&format!("{name}.{method}")),
                _ => {
                    let built = self.constructed_type(object)?;
                    result_of(&format!("{built}.{method}"))
                }
            },
            _ => None,
        }
    }

    /// `...values` forwards a variadic parameter as the whole variadic tail
    /// of a call; a formatting callee accepts only another formatting tail
    /// (each value already its text), and mixed tails (`g(x, ...xs)` of
    /// `fn g(...xs: T)`) are not supported. They failed in code generation.
    fn reject_unsupported_spread(
        &mut self,
        callee: Option<&Symbol>,
        receiver: bool,
        args: &[Expr],
        named_args: &[(String, Expr)],
    ) {
        let Some(spread) = args.iter().position(|arg| matches!(arg.node, ExprKind::Spread(_))) else {
            return;
        };
        let forwards_text = matches!(&args[spread].node, ExprKind::Spread(inner)
            if matches!(&inner.node, ExprKind::Ident(name)
                if self.resolve_symbol(name).is_some_and(|symbol| {
                    symbol.attributes.iter().any(|attribute| attribute == "str_variadic")
                })));
        // The callee takes one tail, either the forwarded one or one built
        // from the placeholders of a literal template. A template without a
        // `{}` shows no forwarded value.
        let template = callee.filter(|symbol| forwards_text && has_template_parameter(symbol)).and_then(|symbol| {
            let index = symbol.params.len().checked_sub(usize::from(receiver) + 2)?;
            crate::parser::format::expand_format_call_args(args.get(index..)?)
        });
        if template.is_some_and(|template| {
            template.args.len() > 1 && template.args.iter().any(|value| matches!(value.node, ExprKind::Spread(_)))
        }) {
            self.push_error(
                args[spread].span,
                "S08",
                "a template with `{expr}` placeholders cannot forward `...values` as well: only one of them gives the values of the tail; format the text first".to_string(),
            );
            return;
        }
        let supported = spread + 1 == args.len()
            && named_args.is_empty()
            && callee.is_some_and(|symbol| {
                // A template call (`println(template, ...args)`) expands its
                // placeholders over the tail; a bare `...ds: Display` tail
                // takes each forwarded value as it is.
                let params = symbol.params.len().saturating_sub(usize::from(receiver));
                let formats = has_template_parameter(symbol);
                symbol.variadic && params == args.len() && (forwards_text || !formats)
            });
        if !supported {
            self.push_error(
                args[spread].span,
                "S08",
                "`...values` forwards a variadic parameter only as the whole variadic tail of a call to a variadic function that does not format its arguments".to_string(),
            );
            return;
        }
        // A `...: Display` tail holds each value's text: a forwarded tail of
        // other values passed them as texts (`vd(...xs)` of `...xs: i64`
        // read invalid memory, plan C20fo). Text tails (`str`, `&str`, a
        // `Display` tail) forward as they are.
        let display_callee = callee.is_some_and(|symbol| symbol.attributes.iter().any(|attribute| attribute == "str_variadic"));
        if display_callee && !forwards_text {
            let element = match &args[spread].node {
                ExprKind::Spread(inner) => match &inner.node {
                    ExprKind::Ident(name) => self.resolve_symbol(name).and_then(|symbol| match symbol.ty.map(|ty| self.resolve_type_aliases(&ty)) {
                        Some(TypeKind::Slice { elem_ty }) => Some(self.resolve_type_aliases(&elem_ty.node)),
                        _ => None,
                    }),
                    _ => None,
                },
                _ => None,
            };
            let text = element.as_ref().is_some_and(|element| match element {
                TypeKind::Str => true,
                TypeKind::Ref { inner } => matches!(self.resolve_type_aliases(&inner.node), TypeKind::Str),
                _ => false,
            });
            if !text {
                let shown = element.map_or_else(|| "?".to_string(), |element| element.to_string());
                self.push_error(
                    args[spread].span,
                    "S08",
                    format!("`...values` of `{shown}` cannot be forwarded to a `...: Display` tail, which takes each value's text; only another `...: Display` tail forwards (format the values first)"),
                );
            }
        }
    }

    /// Positional arguments of a generic call without type arguments: the
    /// non-closure arguments first, inferring the generic parameters from
    /// their types, then each closure against its parameter type with those
    /// parameters substituted (`map(|a| a + 1, 3)` checks `|a|` as
    /// `fn(i32) i32`, plan item 48 audit).
    fn type_check_generic_closure_arguments(
        &mut self,
        args: &[Expr],
        reachable: bool,
        raw_params: &[TypeKind],
        binders: &[String],
    ) -> Vec<ExprEval> {
        let parameter = |index: usize| raw_params.get(index).or_else(|| raw_params.last());
        let mut substitution = std::collections::HashMap::new();
        let mut result = vec![ExprEval::default(); args.len()];
        for (index, arg) in args.iter().enumerate() {
            if matches!(strip_expr_groups(arg).node, ExprKind::Closure { .. }) {
                continue;
            }
            let expected = parameter(index)
                .map(|param| contextual_call_parameter(param, binders, &std::collections::HashMap::new()));
            result[index] = self.type_check_argument(arg, reachable, expected.as_ref(), None, None);
            if let (Some(param), Some(actual)) = (parameter(index), result[index].ty.as_ref()) {
                self.infer_call_subst(param, actual, binders, &mut substitution);
            }
        }
        for (index, arg) in args.iter().enumerate() {
            if !matches!(strip_expr_groups(arg).node, ExprKind::Closure { .. }) {
                continue;
            }
            let expected = parameter(index).map(|param| contextual_call_parameter(param, binders, &substitution));
            result[index] = self.type_check_expr_expected(arg, reachable, expected.as_ref());
        }
        result
    }

    /// A function type names no parameters, so a call through a `fn` value
    /// takes positional arguments only; reports whether it had others.
    fn reject_named_args_of_function_value(&mut self, named_args: &[(String, Expr)]) -> bool {
        for (name, argument) in named_args {
            self.push_error(
                argument.span,
                "S09",
                format!("named argument `{name}` in a call through a `fn` value: a function type names no parameters"),
            );
        }
        !named_args.is_empty()
    }

    fn validate_named_args(
        &mut self,
        _span: Span,
        fn_name: &str,
        named_args: &[(String, Expr)],
        positional_count: usize,
    ) {
        let param_names = self
            .fn_param_names
            .get(fn_name)
            .cloned()
            .unwrap_or_default();
        let receiver_offset = self
            .resolve_symbol(fn_name)
            .map_or(0, |sym| sym.params.len().saturating_sub(param_names.len()));
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        for (arg_name, arg_expr) in named_args {
            if !seen.insert(arg_name.clone()) {
                self.push_error(
                    arg_expr.span,
                    "S09",
                    format!("duplicate named argument `{}`", arg_name),
                );
                continue;
            }
            let Some(pos) = param_names.iter().position(|p| p == arg_name) else {
                self.push_error(
                    arg_expr.span,
                    "S09",
                    format!(
                        "unknown parameter name `{}` for function `{}`",
                        arg_name, fn_name
                    ),
                );
                continue;
            };
            if pos + receiver_offset < positional_count {
                self.push_error(
                    arg_expr.span,
                    "S09",
                    format!(
                        "named argument `{}` conflicts with positional argument at position {}",
                        arg_name,
                        pos + receiver_offset + 1
                    ),
                );
                continue;
            }
            // Types are checked by `check_function_call` against the
            // signature after generic substitution.
        }
    }

    /// Argument evaluations in declaration-slot order, for generic inference:
    /// positional arguments keep their slots and each named argument moves to
    /// its parameter's slot. Unsupplied slots have no type.
    fn slot_ordered_evals(
        &self,
        fn_name: &str,
        sym: &Symbol,
        positional_count: usize,
        named_args: &[(String, Expr)],
        arg_evals: &[ExprEval],
    ) -> Vec<ExprEval> {
        let positional = positional_count.min(arg_evals.len());
        let mut ordered = arg_evals[..positional].to_vec();
        let names = self
            .fn_param_names
            .get(fn_name)
            .cloned()
            .unwrap_or_default();
        let receiver_offset = sym.params.len().saturating_sub(names.len());
        for (index, (name, _)) in named_args.iter().enumerate() {
            let (Some(position), Some(eval)) = (
                names.iter().position(|parameter| parameter == name),
                arg_evals.get(positional + index),
            ) else {
                continue;
            };
            let slot = position + receiver_offset;
            if ordered.len() <= slot {
                ordered.resize(slot + 1, ExprEval::default());
            }
            ordered[slot] = eval.clone();
        }
        ordered
    }

    /// The item type `T` of an iterator: a named type whose methods
    /// `has_next(self) bool` and `next(self) Option[T]` drive `for x : it`.
    pub(super) fn iterator_item_type(&self, ty: &TypeKind) -> Option<TypeKind> {
        let (name, type_args) = match self.resolve_type_aliases(ty) {
            TypeKind::Named { name, type_args } => (name, type_args),
            // A trait object iterates through its trait's methods, which take
            // the object by reference.
            TypeKind::Dyn { trait_name } => {
                let methods = self.trait_method_signatures.get(trait_name.as_str())?;
                let by_reference = |method: &str| {
                    methods.get(method).filter(|signature| {
                        signature.has_explicit_receiver
                            && signature.generic_params.is_empty()
                            && matches!(signature.params.first(), Some(TypeKind::Ref { .. } | TypeKind::MutRef { .. }))
                    })
                };
                if !matches!(by_reference("has_next")?.return_ty, TypeKind::Bool) {
                    return None;
                }
                let TypeKind::Named { name, type_args: item } = &by_reference("next")?.return_ty else {
                    return None;
                };
                return (name == "Option" && item.len() == 1).then(|| item[0].node.clone());
            }
            _ => return None,
        };
        let has_next = self.resolve_symbol(&format!("{name}.has_next"))?;
        if !matches!(has_next.ty, Some(TypeKind::Bool)) {
            return None;
        }
        let next = self.resolve_symbol(&format!("{name}.next"))?;
        let TypeKind::Named { name: option, type_args: item } = next.ty.as_ref()? else {
            return None;
        };
        if option != "Option" || item.len() != 1 {
            return None;
        }
        let item = item[0].node.clone();
        if type_args.is_empty() {
            return Some(item);
        }
        // The protocol is found by the type's name, so an impl for other
        // type arguments (`impl Cnt[[i64; 4]]` over a `Cnt[i64]`) does not
        // drive this loop, as it does not take an ordinary call (plan C20ge).
        let concrete = TypeKind::Named { name: name.clone(), type_args: type_args.clone() };
        if !["has_next", "next"].iter().all(|method| self.method_receiver_covers(&format!("{name}.{method}"), &concrete)) {
            return None;
        }
        // The item's parameters are the impl's binders, bound by the
        // receiver (`B` of `impl It[i64, B]` over `It[i64, f64]` is f64).
        let mangled = format!("{name}.next");
        let mut substitution = std::collections::HashMap::new();
        if let Some(receiver) = self.resolve_symbol(&mangled).and_then(|symbol| symbol.params.first().cloned()) {
            let receiver = match receiver {
                TypeKind::Ref { inner } | TypeKind::MutRef { inner } => inner.node,
                other => other,
            };
            let impl_params = self.impl_generic_params.get(&mangled).cloned().unwrap_or_default();
            self.infer_call_subst(&receiver, &concrete, &impl_params, &mut substitution);
        }
        Some(substitute_type_kind(&item, &substitution))
    }

    /// Whether the impl that declares the method `mangled` covers the
    /// receiver value type `receiver` (an impl for `W[i64]` does not cover a
    /// `W[String]`), as an ordinary method call checks.
    fn method_receiver_covers(&self, mangled: &str, receiver: &TypeKind) -> bool {
        let Some(sym) = self.resolve_symbol(mangled) else {
            return false;
        };
        let Some(expected) = sym.params.first() else {
            return true;
        };
        let expected = match expected {
            TypeKind::Ref { inner } | TypeKind::MutRef { inner } => &inner.node,
            other => other,
        };
        let impl_params = self.impl_generic_params.get(mangled).cloned().unwrap_or_default();
        let mut subst = std::collections::HashMap::new();
        self.infer_call_subst(expected, receiver, &impl_params, &mut subst);
        let expected = self.resolve_type_aliases(&substitute_type_kind(expected, &subst));
        self.types_compatible(&expected, receiver)
    }

    /// Whether a type-qualified call supplies as many arguments (positional
    /// and named) as `sym` takes; S10 otherwise.
    fn check_associated_call_arity(&mut self, span: Span, sym: &Symbol, supplied: usize) -> bool {
        let fixed = if sym.variadic { sym.params.len().saturating_sub(1) } else { sym.params.len() };
        if (!sym.variadic && supplied != fixed) || (sym.variadic && supplied < fixed) {
            self.push_error(
                span,
                "S10",
                format!("expected {} argument(s), got {}", fixed, supplied),
            );
            return false;
        }
        true
    }

    /// Arity and positional argument types of a type-qualified call
    /// `Type.function(...)`, checked like a free function call. Named
    /// arguments are validated by `validate_named_args` and type-checked by
    /// `check_associated_named_arguments`. Display-converted format tails are
    /// left to the format rules.
    fn check_associated_call_arguments(
        &mut self,
        span: Span,
        sym: &Symbol,
        params: &[TypeKind],
        args: &[Expr],
        arg_evals: &[ExprEval],
        named_count: usize,
    ) {
        if !self.check_associated_call_arity(span, sym, args.len() + named_count) {
            return;
        }
        self.reject_unsupported_spread(Some(sym), false, args, &[]);
        let fixed = if sym.variadic { params.len().saturating_sub(1) } else { params.len() };
        let format_tail = sym.attributes.iter().any(|attribute| attribute == "str_variadic");
        // A `...: Display` function of a type formats like a free one (plan
        // C20hf).
        if format_tail {
            let from = self.current_function.last().cloned().unwrap_or_else(|| "__program__".to_string());
            self.add_dependency_edge(DependencyKind::Call, &from, "fmt.format");
            if has_template_parameter(sym)
                && let Some(expanded) = crate::parser::format::expand_format_call_args(
                    &crate::parser::format::format_template_and_values(args, fixed),
                )
            {
                self.check_format_specs(&expanded);
            }
        }
        for (index, (arg, eval)) in args.iter().zip(arg_evals).enumerate() {
            let expected = if index < fixed {
                &params[index]
            } else if format_tail {
                self.check_display_argument(eval.ty.as_ref(), arg.span);
                continue;
            } else {
                match params.last() {
                    Some(element) => element,
                    None => continue,
                }
            };
            if let Some(actual) = &eval.ty
                && !self.check_argument_compat(arg, expected, actual)
            {
                self.push_error(
                    self.written_argument_span(arg),
                    "S08",
                    format!("arg {}: expected {}, got {}{}", index + 1, expected, actual, self.dyn_impl_target_note(expected, actual)),
                );
            }
        }
    }

    /// Check each named argument of a type-qualified call against its
    /// parameter (C20ew: `W.clr(b=1, a=&s)` passed a shared `&String` to
    /// `a: &String!` unchecked), as `check_function_call` does.
    fn check_associated_named_arguments(
        &mut self,
        sym: &Symbol,
        params: &[TypeKind],
        param_names: &[String],
        named_args: &[(String, Expr)],
        named_evals: &[ExprEval],
    ) {
        let receiver_offset = params.len().saturating_sub(param_names.len());
        let fixed = if sym.variadic { params.len().saturating_sub(1) } else { params.len() };
        let format_tail = sym.attributes.iter().any(|attribute| attribute == "str_variadic");
        for ((argument_name, argument), eval) in named_args.iter().zip(named_evals) {
            let Some(parameter_index) = param_names.iter().position(|parameter| parameter == argument_name) else {
                continue;
            };
            let slot = parameter_index + receiver_offset;
            if format_tail && slot >= fixed {
                continue;
            }
            let (Some(param_ty), Some(actual_ty)) = (params.get(slot), &eval.ty) else {
                continue;
            };
            if !self.check_argument_compat(argument, param_ty, actual_ty) {
                self.push_error(
                    self.written_argument_span(argument),
                    "S08",
                    format!(
                        "named argument `{argument_name}`: expected {param_ty}, got {actual_ty}{}",
                        self.dyn_impl_target_note(param_ty, actual_ty)
                    ),
                );
            }
        }
    }

    /// Mark `args[0]` as a format template when `callee` is a format function
    /// (`@format`/`str_variadic`): its braces follow the format-call rules.
    /// Format specs the runtime implements: `x`, `X`, `o`, `b` (optionally
    /// with `#`) for integers and `.N` (N from 0 to 9) for floats. Anything
    /// else would be silently ignored, so it is an error.
    fn check_format_specs(&mut self, expanded: &crate::parser::format::ExpandedFormatArgs) {
        for (name, span) in &expanded.invalid {
            self.push_error(
                *span,
                "S01",
                format!("cannot parse the placeholder expression `{name}`; write `{{{{` and `}}}}` for literal braces"),
            );
        }
        for (argument, spec) in expanded.args.iter().zip(&expanded.specs) {
            if spec.is_empty() {
                continue;
            }
            let ty = self
                .latest_annotation(argument.span)
                .and_then(|annotation| annotation.ty.clone())
                .map(|ty| match self.resolve_type_aliases(&ty) {
                    // Formatting reads through references.
                    TypeKind::Ref { inner } | TypeKind::MutRef { inner } => self.resolve_type_aliases(&inner.node),
                    other => other,
                });
            let supported = match &ty {
                Some(ty) if Self::is_integer(ty) => {
                    matches!(spec.as_str(), "x" | "#x" | "X" | "#X" | "o" | "#o" | "b" | "#b")
                }
                Some(TypeKind::Float32 | TypeKind::Float64) => {
                    spec.len() == 2 && spec.starts_with('.') && spec.as_bytes()[1].is_ascii_digit()
                }
                // Unknown types were reported by the argument check.
                None => true,
                Some(_) => false,
            };
            if !supported {
                let ty = ty.map_or_else(|| "?".to_string(), |ty| ty.to_string());
                self.push_error(
                    argument.span,
                    "S01",
                    format!(
                        "unsupported format spec `{{:{spec}}}` for `{ty}`: integers accept `x`, `X`, `o`, `b` (optionally with `#`), floats accept `.N` with N from 0 to 9"
                    ),
                );
            }
        }
    }

    /// A callee without a template parameter (`fn cnt(...xs: Display)`,
    /// `fn cnt(self: &L, ...xs: Display)`) formats nothing: its first literal
    /// is an ordinary value whose placeholders run there (batch 5 review
    /// round 2: they were checked as a template's but never ran).
    fn note_format_template(
        &mut self,
        callee: Option<&str>,
        args: &[Expr],
        named_args: &[(String, Expr)],
        receiver: bool,
    ) {
        let Some(symbol) = callee.and_then(|name| self.resolve_symbol(name)) else {
            return;
        };
        let template = if self.is_runtime_panic(&symbol) {
            0
        } else if has_template_parameter(&symbol) {
            symbol.params.len() - 2 - usize::from(receiver)
        } else {
            return;
        };
        // `log(level="info", template="n={n}")`.
        let named = || {
            let names = self.fn_param_names.get(callee?)?;
            let name = names.len().checked_sub(2).and_then(|index| names.get(index))?;
            named_args.iter().find(|(argument, _)| argument == name).map(|(_, value)| value)
        };
        let Some(first) = args.get(template).or_else(named) else { return };
        let ExprKind::Literal(Literal::String(text)) = &first.node else {
            return;
        };
        // Without placeholders the literal is plain text: its `{{`/`}}` read
        // as single braces like any other literal.
        if matches!(
            crate::parser::format::classify_string_literal(text),
            crate::parser::format::StringLiteralForm::Plain(_)
        ) {
            return;
        }
        self.format_template_literals.insert((first.span.start, first.span.end));
    }

    /// The `{expr}` placeholders of a string literal run where it is
    /// written. In a format call's template that is before the explicit
    /// values (plan C20ec), so definite initialization sees
    /// `println("{x} {}", (x = 5))` read `x` first.
    fn type_check_template_placeholders(&mut self, template: &Expr, reachable: bool) {
        let Some(expanded) =
            crate::parser::format::expand_format_call_args(std::slice::from_ref(template))
        else {
            return;
        };
        self.format_placeholder_depth += 1;
        self.contextual_expected_types.push_part(None, false);
        for argument in &expanded.args {
            self.type_check_placeholder(argument, reachable);
        }
        self.contextual_expected_types.pop();
        self.format_placeholder_depth -= 1;
    }

    /// A `{expr}` placeholder of an interpolated template. A `void` call
    /// has no value to format (`"{nothing()}"` printed a garbage register,
    /// plan C20bt).
    fn type_check_placeholder(&mut self, argument: &Expr, reachable: bool) {
        let eval = self.type_check_expr(argument, reachable);
        if matches!(eval.ty.as_ref().map(|ty| self.resolve_type_aliases(ty)), Some(TypeKind::Void)) {
            self.push_error(argument.span, "S01", "a `void` expression has no value to interpolate".to_string());
            return;
        }
        // It is shown like a `{}` value: `"{a}"` of an array printed its
        // first element, `"{f}"` a code address (plan C20fh), and a user
        // `Display` type failed in code generation (plan C20eh). An operand
        // without a type was reported where it was checked.
        if eval.ty.is_some() {
            self.check_display_argument(eval.ty.as_ref(), argument.span);
        }
    }

    /// D-020: an ordinary string literal is a format string. Without
    /// placeholders it is a `str` whose `{{`/`}}` are single braces; with
    /// `{expr}` placeholders it formats to an owned `String`.
    fn type_check_string_literal(&mut self, expr: &Expr, text: &str, reachable: bool) -> ExprEval {
        let view = TypeKind::Ref {
            inner: Box::new(Spanned::new(TypeKind::Str, expr.span)),
        };
        match crate::parser::format::classify_string_literal(text) {
            crate::parser::format::StringLiteralForm::Plain(plain) => ExprEval {
                ty: Some(view),
                const_value: Some(ConstValue::String(plain)),
            },
            crate::parser::format::StringLiteralForm::Invalid(message) => {
                self.push_error(expr.span, "S01", message);
                ExprEval {
                    ty: Some(view),
                    const_value: None,
                }
            }
            crate::parser::format::StringLiteralForm::Interpolated => {
                let from = self
                    .current_function
                    .last()
                    .cloned()
                    .unwrap_or_else(|| "__program__".to_string());
                self.add_dependency_edge(DependencyKind::Call, &from, "fmt.format");
                self.type_check_template_placeholders(expr, reachable);
                if let Some(expanded) =
                    crate::parser::format::expand_format_call_args(std::slice::from_ref(expr))
                {
                    self.check_format_specs(&expanded);
                }
                let string = self
                    .resolve_symbol("fmt.format")
                    .and_then(|symbol| symbol.ty.clone())
                    .unwrap_or(TypeKind::Named {
                        name: "String".to_string(),
                        type_args: Vec::new(),
                    });
                ExprEval {
                    ty: Some(string),
                    const_value: None,
                }
            }
        }
    }

    /// The S04 message for `path.member` when `path` is a module namespace
    /// spelling without such a member. Enum variants are not reachable
    /// through module paths yet (`lib.Shape.Circle`); name the remedy.
    fn missing_module_member_message(&self, object: &Expr, member: &str) -> String {
        let Some((base, path)) = Self::extract_field_chain(object) else {
            return format!("'{member}' is not exported by '{member}'");
        };
        let owner = path.last().map_or(base.as_str(), String::as_str);
        if let Some((module, _)) = std::iter::once(base.as_str())
            .chain(path.iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join(".")
            .rsplit_once('.')
            .map(|(module, enum_name)| (module.to_string(), enum_name.to_string()))
            && self
                .enums
                .get(owner)
                .is_some_and(|info| info.variants.contains_key(member))
        {
            return format!(
                "enum variants cannot be reached through a module path yet: add `import {module}.{owner};` and write `{owner}.{member}`"
            );
        }
        format!("'{member}' is not exported by '{owner}'")
    }

    /// Infer every generic argument of a call without explicit ones from its
    /// positional argument types; `None` when some binder stays unknown.
    fn infer_call_type_args(
        &self,
        sym: &Symbol,
        arg_evals: &[ExprEval],
        span: Span,
    ) -> Option<Vec<Type>> {
        if sym.generic_params.is_empty() || dispatches_on_arguments(sym) {
            return None;
        }
        let mut subst = std::collections::HashMap::new();
        for (param, eval) in sym.params.iter().zip(arg_evals) {
            if let Some(actual) = &eval.ty {
                self.infer_call_subst(param, actual, &sym.generic_params, &mut subst);
            }
        }
        sym.generic_params
            .iter()
            .map(|param| {
                subst
                    .get(param)
                    .filter(|ty| !matches!(ty, TypeKind::Error))
                    .map(|ty| Spanned::new(ty.clone(), span))
            })
            .collect()
    }

    /// The type parameters of `sym` its arguments leave unbound: with no
    /// type arguments given, such a call would run the unspecialized
    /// function (`sz()` of `fn sz[T]() usize`, or `take([d, e])` in a body
    /// whose own `T` shares the name: plan C20fl). An argument with no type
    /// (`None`) binds none.
    fn uninferred_type_params(&self, name: &str, sym: &Symbol, arg_evals: &[ExprEval]) -> Vec<String> {
        if sym.generic_params.is_empty()
            || builtin_constructor_kind(name, sym).is_some()
            || sym
                .attributes
                .iter()
                .any(|attribute| matches!(attribute.as_str(), "intrinsic" | "syscall" | "api"))
        {
            return Vec::new();
        }
        let mut subst = std::collections::HashMap::new();
        for (param, eval) in sym.params.iter().zip(arg_evals) {
            if let Some(actual) = &eval.ty {
                self.infer_call_subst(param, actual, &sym.generic_params, &mut subst);
            }
        }
        sym.generic_params
            .iter()
            .filter(|param| {
                subst
                    .get(*param)
                    .is_none_or(|ty| type_contains_error(&self.resolve_type_aliases(ty)))
            })
            .cloned()
            .collect()
    }

    /// The explicit type arguments of a call of `name`, a function of a
    /// generic type: they name every parameter, the type's first
    /// (`Generic.create[i32](..)`), or only the function's own (`S.sz[i64]()`,
    /// the impl's then come from the arguments). Another count is S08, and
    /// a function of no type parameters ignores them.
    fn explicit_type_arguments(
        &mut self,
        name: &str,
        all: &[String],
        own: &[String],
        type_args: &[Type],
        span: Span,
    ) -> std::collections::HashMap<String, TypeKind> {
        if type_args.is_empty() || all.is_empty() {
            return std::collections::HashMap::new();
        }
        let Some(named) = explicitly_named_params(all, own, type_args.len()) else {
            self.report_type_argument_count(name, all, own, type_args.len(), span);
            return std::collections::HashMap::new();
        };
        named
            .iter()
            .zip(type_args)
            .map(|(param, argument)| (param.clone(), self.resolve_type_aliases(&argument.node)))
            .collect()
    }

    /// S08 for explicit type arguments that name neither every parameter of
    /// a generic type's function nor only the function's own.
    fn report_type_argument_count(&mut self, name: &str, all: &[String], own: &[String], got: usize, span: Span) {
        let accepted = if own.is_empty() || own.len() == all.len() {
            format!("{} type argument(s) (`{}`)", all.len(), all.join("`, `"))
        } else {
            format!(
                "{} type argument(s) (`{}`) or only the function's own {} (`{}`)",
                all.len(),
                all.join("`, `"),
                own.len(),
                own.join("`, `")
            )
        };
        self.push_error(span, "S08", format!("`{name}` takes {accepted}, got {got}"));
    }

    /// What can bind the `unbound` type parameters of a call of `resolved`:
    /// the declared result type only when each of them is a parameter of the
    /// function's impl that the result type names (`HashMap[K, V]` of
    /// `HashMap.new`), otherwise explicit
    /// type arguments (`W.gsz[T, U]()` of a `usize` result).
    fn uninferred_type_args_hint(
        &self,
        written: &str,
        resolved: &str,
        unbound: &[String],
        result: Option<&TypeKind>,
    ) -> String {
        let impl_params = self.impl_generic_params.get(resolved).cloned().unwrap_or_default();
        let from_result = unbound.iter().all(|param| {
            impl_params.contains(param) && result.is_some_and(|result| result_type_arguments_mention(result, param))
        });
        if !from_result {
            format!("pass the type arguments explicitly (`{written}[..](..)`)")
        } else {
            "declare the result's type".to_string()
        }
    }

    /// S08 for a call whose type parameters stay unbound, unless the call
    /// already has an error since `reported_before` (its arguments, arity, a
    /// named argument, an argument type) or an argument stands for an earlier
    /// error (`argument_inherits_an_error`): the S08 would only repeat it.
    /// `written` is the callee as written.
    fn reject_uninferred_type_args(
        &mut self,
        written: &str,
        unbound: &[String],
        inherited_error: bool,
        reported_before: usize,
        hint: &str,
        span: Span,
    ) -> bool {
        if unbound.is_empty()
            || self.errors.len() > reported_before
            || (inherited_error && !self.errors.is_empty())
        {
            return false;
        }
        self.push_error(
            span,
            "S08",
            format!(
                "cannot infer type argument `{}` of `{written}` from the arguments; {hint}",
                unbound.join("`, `")
            ),
        );
        true
    }

    /// A call's arguments in the order `type_check_call_arguments` typed
    /// them: the positional ones, then the named ones.
    fn call_arguments<'a>(args: &'a [Expr], named_args: &'a [(String, Expr)]) -> impl Iterator<Item = &'a Expr> {
        args.iter().chain(named_args.iter().map(|(_, value)| value))
    }

    /// Whether a call's argument stands for an error reported before it:
    /// the argument has no type, or its type holds an error placeholder that
    /// is not its own. A sum constructor without context (`None` for
    /// `Option[T]` is `Option[<error>]`) reports nothing itself, so a call it
    /// leaves unbound is still S08 (C20fl review 3: any earlier error in the
    /// program suppressed it).
    fn argument_inherits_an_error(&self, arg: &Expr, eval: &ExprEval) -> bool {
        let Some(ty) = &eval.ty else {
            return true;
        };
        let ty = self.resolve_type_aliases(ty);
        if matches!(ty, TypeKind::Error) {
            return true;
        }
        type_contains_error(&ty) && !self.is_contextless_sum_constructor(arg)
    }

    /// `None`, `Some(x)`, `Ok(x)`, `Err(e)` and their qualified forms
    /// (`Option.None`, `Result.Ok(x)`): their type's other payload comes from
    /// the context.
    fn is_contextless_sum_constructor(&self, expr: &Expr) -> bool {
        let builtin = |name: &str| {
            self.resolve_symbol(name)
                .is_some_and(|symbol| builtin_constructor_kind(name, &symbol).is_some())
        };
        let qualified = |object: &Expr, variant: &str| {
            matches!(&object.node, ExprKind::Ident(enum_name)
                if matches!(enum_name.as_str(), "Option" | "Result")
                    && self.enums.get(enum_name.as_str()).is_some_and(|info| info.variants.contains_key(variant)))
        };
        match &expr.node {
            ExprKind::Group(inner) => self.is_contextless_sum_constructor(inner),
            ExprKind::Ident(name) => builtin(name),
            ExprKind::Call { callee, .. } => matches!(&callee.node, ExprKind::Ident(name) if builtin(name)),
            ExprKind::Field { object, name } => qualified(object, name),
            ExprKind::MethodCall { object, method, .. } => qualified(object, method),
            _ => false,
        }
    }

    /// A rejected call's result: its unbound type parameters are errors
    /// (`Option[T]` is `Option[<error>]`), a concrete result keeps its type so
    /// later errors are still reported (C20fl review 2).
    fn unbound_result_type(ty: &TypeKind, unbound: &[String]) -> TypeKind {
        let errors: std::collections::HashMap<String, TypeKind> =
            unbound.iter().map(|param| (param.clone(), TypeKind::Error)).collect();
        substitute_type_kind(ty, &errors)
    }

    fn check_function_call(
        &mut self,
        name: &str,
        callee_span: Span,
        call_span: Span,
        args: &[Expr],
        named_args: &[(String, Expr)],
        arg_evals: &[ExprEval],
        sym: &Symbol,
        type_args: &[Type],
    ) -> ExprEval {
        let from = self
            .current_function
            .last()
            .cloned()
            .unwrap_or_else(|| "__program__".to_string());
        // Resolve alias imports to the original function name for call tracking.
        // `import foo.bar as baz` → record counts and edges under "bar", not "baz".
        let canonical = if sym.is_import {
            sym.import_path
                .as_ref()
                .and_then(|p| p.rsplit('.').next())
                .unwrap_or(name)
        } else {
            name
        };
        *self.call_counts.entry(canonical.to_string()).or_insert(0) += 1;

        // Built-in sum-type constructors are polymorphic, but they are not
        // runtime `any` functions. Preserve every type known at the call site
        // and use the internal error sentinel only for the opposite payload,
        // which is supplied by surrounding Option/Result context.
        if let Some(constructor) = builtin_constructor_kind(name, sym) {
            let expected_args = usize::from(constructor != "None");
            if arg_evals.len() != expected_args {
                self.push_error(
                    callee_span,
                    "S08",
                    format!("{constructor} expects exactly {expected_args} argument(s)"),
                );
                return ExprEval::default();
            }
            if constructor == "None" {
                return ExprEval {
                    ty: Some(TypeKind::Named {
                        name: "Option".to_string(),
                        type_args: vec![Spanned::new(TypeKind::Error, callee_span)],
                    }),
                    const_value: None,
                };
            }
            let payload = arg_evals[0].ty.clone().unwrap_or(TypeKind::Error);
            let span = args.first().map_or(callee_span, |arg| arg.span);
            let resolved_payload = self.resolve_type_aliases(&payload);
            if !matches!(resolved_payload, TypeKind::Error)
                && crate::runtime_layout::runtime_value_layout(&resolved_payload)
                    .slot_count().is_none()
            {
                self.push_error(
                    span,
                    "S14",
                    format!(
                        "{constructor} payload `{resolved_payload}` cannot be stored through the current one-slot enum representation"
                    ),
                );
            }
            let type_args = match constructor {
                "Some" => vec![Spanned::new(payload, span)],
                "Ok" => vec![
                    Spanned::new(payload, span),
                    Spanned::new(TypeKind::Error, span),
                ],
                "Err" => vec![
                    Spanned::new(TypeKind::Error, span),
                    Spanned::new(payload, span),
                ],
                _ => unreachable!(),
            };
            let enum_name = if constructor == "Some" {
                "Option"
            } else {
                "Result"
            };
            return ExprEval {
                ty: Some(TypeKind::Named {
                    name: enum_name.to_string(),
                    type_args,
                }),
                const_value: None,
            };
        }

        let ownership_type_args = type_args
            .iter()
            .map(|ty| ty.node.clone())
            .collect::<Vec<_>>();
        self.record_ownership_call_site(call_span, Some((name, &ownership_type_args)));
        if !type_args.is_empty() && type_args.len() != sym.generic_params.len() {
            self.push_error(
                callee_span,
                "S08",
                format!(
                    "function `{name}` expects {} type argument(s), got {}",
                    sym.generic_params.len(),
                    type_args.len()
                ),
            );
            return ExprEval::default();
        }

        // Build substitution map if this is a generic function call with type arguments.
        let subst: std::collections::HashMap<String, TypeKind> =
            if !sym.generic_params.is_empty() && type_args.len() == sym.generic_params.len() {
                let mut map = std::collections::HashMap::new();
                for (param, arg) in sym.generic_params.iter().zip(type_args.iter()) {
                    map.insert(param.clone(), arg.node.clone());
                }
                map
            } else {
                std::collections::HashMap::new()
            };

        // Record monomorphization and add dependency edge.
        if !subst.is_empty() {
            let type_kinds: Vec<TypeKind> = type_args.iter().map(|t| t.node.clone()).collect();
            let mangled = mangle_monomorphized(name, &type_kinds);
            if !self.has_monomorphization(name, &type_kinds, &mangled) {
                self.monomorphizations.push(MonomorphizationInfo {
                    fn_name: name.to_string(),
                    type_args: type_kinds.clone(),
                    mangled_name: mangled.clone(),
                });
            }
            self.add_dependency_edge(DependencyKind::Call, &from, &mangled);
        } else {
            self.add_dependency_edge(DependencyKind::Call, &from, canonical);
        }

        // Apply substitution to param types for checking.
        let substituted_params: Vec<TypeKind> = if !subst.is_empty() {
            sym.params
                .iter()
                .map(|p| substitute_type_kind(p, &subst))
                .collect()
        } else if !sym.generic_params.is_empty() {
            // A generic intrinsic dispatches on its arguments and records no
            // type arguments; its parameters still mean the arguments' types,
            // not a visible type or parameter called `T` too.
            let mut inferred = std::collections::HashMap::new();
            for (param, eval) in sym.params.iter().zip(arg_evals) {
                if let Some(actual) = &eval.ty {
                    self.infer_call_subst(param, actual, &sym.generic_params, &mut inferred);
                }
            }
            sym.params.iter().map(|param| substitute_type_kind(param, &inferred)).collect()
        } else {
            sym.params.clone()
        };

        {
            let symbol = sym.clone();
            self.reject_unsupported_spread(Some(&symbol), false, args, &[]);
        }
        // str_variadic fns with >1 arg cause codegen to inject a call to "format".
        if sym.attributes.contains(&"str_variadic".to_string()) {
            self.add_dependency_edge(DependencyKind::Call, &from, "fmt.format");
            // The explicit arguments and the template's placeholders were
            // checked as call arguments (`type_check_template_placeholders`).
            // The fixed parameters before the template are not values (plan
            // C20ej). A panic message is the first argument of its call.
            let panics = self.is_runtime_panic(&sym);
            let fixed = if panics { 1 } else { sym.params.len().saturating_sub(1) };
            if (panics || has_template_parameter(&sym))
                && let Some(expanded) = crate::parser::format::expand_format_call_args(
                    &crate::parser::format::format_template_and_values(args, fixed),
                )
            {
                self.check_format_specs(&expanded);
            }
        }
        if sym.unsafe_fn && self.unsafe_depth == 0 {
            self.push_error(
                callee_span,
                "S11",
                format!(
                    "call to unsafe function `{}` requires unsafe block or unsafe fn context",
                    name
                ),
            );
        }

        let is_variadic = sym.variadic;
        let non_variadic_count = if is_variadic {
            substituted_params.len().saturating_sub(1)
        } else {
            substituted_params.len()
        };
        // Special case: panic() — codegen injects file/line hidden args after msg.
        // User writes panic("msg") or panic("msg", "extra"); we type-check as if
        // the signature were panic(msg: str, ...args: str).
        let is_panic = self.is_runtime_panic(&sym);
        let effective_non_variadic_count = if is_panic { 1 } else { non_variadic_count };
        if sym
            .attributes
            .iter()
            .any(|attribute| attribute == "str_variadic")
        {
            for (index, value) in arg_evals
                .iter()
                .enumerate()
                .skip(effective_non_variadic_count)
            {
                if let Some(argument) = args.get(index) {
                    self.check_display_argument(value.ty.as_ref(), argument.span);
                }
            }
        }
        let effective_variadic_elem = if is_panic {
            substituted_params.first()
        } else {
            substituted_params.last()
        };
        // Use total arg count (positional + named, reflected in arg_evals).
        let total_arg_count = arg_evals.len();
        let is_c_variadic = sym.attributes.contains(&"c_variadic".to_string());

        if is_c_variadic {
            if total_arg_count < substituted_params.len() {
                self.push_error(
                    callee_span,
                    "S08",
                    format!(
                        "expected at least {} args, got {}",
                        substituted_params.len(),
                        total_arg_count
                    ),
                );
            }
            for (i, (param_ty, arg_ty)) in substituted_params
                .iter()
                .zip(arg_evals.iter().map(|eval| eval.ty.as_ref()))
                .enumerate()
            {
                if let (Some(arg_ty), Some(arg_expr)) = (arg_ty, args.get(i))
                    && !self.check_argument_compat(arg_expr, param_ty, arg_ty)
                {
                    self.push_error(
                        self.written_argument_span(arg_expr),
                        "S08",
                        format!("arg {}: expected {}, got {}{}", i + 1, param_ty, arg_ty, self.dyn_impl_target_note(param_ty, arg_ty)),
                    );
                }
            }
            for (index, eval) in arg_evals.iter().enumerate().skip(substituted_params.len()) {
                let Some(arg_ty) = &eval.ty else {
                    continue;
                };
                let resolved = self.resolve_type_aliases(arg_ty);
                let supported = (ffi_primitive(&resolved) && !matches!(resolved, TypeKind::Void))
                    || matches!(
                        &resolved,
                        TypeKind::Named { name, type_args }
                            if type_args.is_empty() && self.repr_c_structs.contains(name)
                    );
                if !supported {
                    self.push_error(
                        args.get(index).map_or(callee_span, |arg| arg.span),
                        "S14",
                        format!(
                            "C variadic arg {} has unsupported C ABI type `{}`",
                            index + 1,
                            arg_ty
                        ),
                    );
                }
            }
        } else if !is_variadic && substituted_params.len() != total_arg_count {
            self.push_error(
                callee_span,
                "S08",
                format!(
                    "expected {} args, got {}",
                    substituted_params.len(),
                    total_arg_count
                ),
            );
        } else if is_variadic && total_arg_count < effective_non_variadic_count {
            self.push_error(
                callee_span,
                "S08",
                format!(
                    "expected at least {} args, got {}",
                    effective_non_variadic_count, total_arg_count
                ),
            );
        } else {
            // Type-check non-variadic args.
            let check_count = if is_panic {
                1usize.min(substituted_params.len())
            } else {
                non_variadic_count
            };
            for (i, (arg_expr, arg_eval)) in args.iter().zip(arg_evals.iter()).enumerate() {
                let Some(param_ty) = substituted_params.get(i).filter(|_| i < check_count) else {
                    continue;
                };
                let Some(at) = &arg_eval.ty else {
                    continue;
                };
                if matches!(param_ty, TypeKind::Slice { .. })
                    && matches!(at, TypeKind::Array { .. })
                {
                    self.push_error(
                        self.written_argument_span(arg_expr),
                        "S08",
                        format!(
                            "arg {}: a slice parameter {} borrows its elements; pass `&` of the fixed-size array {} to lend it",
                            i + 1, param_ty, at
                        ),
                    );
                    continue;
                }
                // `&a` of a fixed array lends it as a `[T]` (plan C15): the
                // slice borrows `a` for the call like any `&a` argument.
                if let TypeKind::Slice { elem_ty: slice_elem } = self.resolve_type_aliases(param_ty)
                    && let TypeKind::Ref { inner } = self.resolve_type_aliases(at)
                    && let TypeKind::Array { elem_ty: array_elem, len } = self.resolve_type_aliases(&inner.node)
                {
                    // Only a local array's own elements sit in the slot
                    // blocks a slice reads; an array in a struct field, an
                    // `Array` element or behind a reference may be packed
                    // (review 2026-12-13: `&st.arr` read garbage).
                    if !self.is_local_fixed_array_place(arg_expr) {
                        self.push_error(
                            self.written_argument_span(arg_expr),
                            "S08",
                            format!(
                                "arg {}: only a local fixed-size array (`&a`, `&a[i]` of a nested array) can be lent as a slice {}; copy the elements into a local array or an `Array` first",
                                i + 1, param_ty
                            ),
                        );
                    } else if self.resolve_type_aliases(&slice_elem.node).to_string() == self.resolve_type_aliases(&array_elem.node).to_string() {
                        if let Some(annotation) = self
                            .annotated_exprs
                            .iter_mut()
                            .rev()
                            .find(|annotation| annotation.span == arg_expr.span)
                        {
                            annotation.slice_coercion = Some(len);
                        }
                    } else {
                        self.push_error(
                            self.written_argument_span(arg_expr),
                            "S08",
                            format!("arg {}: expected {}, got {}", i + 1, param_ty, at),
                        );
                    }
                    continue;
                }
                if matches!(param_ty, TypeKind::Array { .. })
                    && matches!(at, TypeKind::Slice { .. })
                {
                    self.push_error(
                        self.written_argument_span(arg_expr),
                        "S08",
                        format!(
                            "arg {}: passing slice {} to fixed-size array parameter {} is not yet supported",
                            i + 1, at, param_ty
                        ),
                    );
                    continue;
                }
                self.complete_sum_argument(arg_expr, at, param_ty);
                if !self.check_argument_compat(arg_expr, param_ty, at) {
                    self.push_error(
                        self.written_argument_span(arg_expr),
                        "S08",
                        format!("arg {}: expected {}, got {}{}", i + 1, param_ty, at, self.dyn_impl_target_note(param_ty, at)),
                    );
                }
            }
            // `arg_evals` stores positional evaluations first and named
            // evaluations afterwards. Validate each named argument against
            // its declared parameter rather than treating it as a missing
            // positional slot.
            let parameter_names = self.fn_param_names.get(name).cloned().unwrap_or_default();
            let receiver_offset = substituted_params
                .len()
                .saturating_sub(parameter_names.len());
            for (named_index, (argument_name, argument)) in named_args.iter().enumerate() {
                let Some(parameter_index) = parameter_names
                    .iter()
                    .position(|parameter| parameter == argument_name)
                else {
                    continue;
                };
                let Some(param_ty) = substituted_params.get(parameter_index + receiver_offset)
                else {
                    continue;
                };
                let Some(Some(actual_ty)) = arg_evals
                    .get(args.len().saturating_add(named_index))
                    .map(|eval| eval.ty.as_ref())
                else {
                    continue;
                };
                if !self.check_argument_compat(argument, param_ty, actual_ty) {
                    self.push_error(
                        argument.span,
                        "S08",
                        format!(
                            "named argument `{argument_name}`: expected {param_ty}, got {actual_ty}"
                        ),
                    );
                }
            }
            // Variadic args checked against the element type.
            if is_variadic
                && !sym
                    .attributes
                    .iter()
                    .any(|attribute| attribute == "str_variadic")
                && let Some(elem_ty) = effective_variadic_elem
            {
                let var_start = effective_non_variadic_count;
                for (i, arg_ty) in arg_evals[var_start..].iter().map(|e| &e.ty).enumerate() {
                    if let Some(at) = arg_ty {
                        if let Some(arg_expr) = args.get(var_start + i) {
                            if !self.check_argument_compat(arg_expr, elem_ty, at) {
                                self.push_error(
                                    self.written_argument_span(arg_expr),
                                    "S08",
                                    format!(
                                        "variadic arg {}: expected {}, got {}",
                                        i + 1,
                                        elem_ty,
                                        at
                                    ),
                                );
                            }
                        } else if !self.types_compatible(at, elem_ty) {
                            self.push_error(
                                callee_span,
                                "S08",
                                format!("variadic arg {}: expected {}, got {}", i + 1, elem_ty, at),
                            );
                        }
                    }
                }
            }
        }

        let return_ty = if !subst.is_empty() {
            sym.ty.as_ref().map(|t| substitute_type_kind(t, &subst))
        } else {
            sym.ty.clone()
        };

        if !subst.is_empty() {
            let type_kinds: Vec<TypeKind> = type_args.iter().map(|t| t.node.clone()).collect();
            self.record_fn_value_layout(
                name,
                &type_kinds,
                &substituted_params,
                return_ty.as_ref(),
                is_variadic,
                callee_span,
            );
        }

        ExprEval {
            ty: return_ty,
            const_value: None,
        }
    }

    fn resolve_checked_parse(
        &mut self,
        span: Span,
        receiver: &Option<TypeKind>,
        type_args: &[Type],
        argument_count: usize,
    ) -> Option<TypeKind> {
        if argument_count != 0 || type_args.len() != 1 {
            self.push_error(
                span,
                "S08",
                "parse expects one type argument and no value arguments: parse[T]()".to_string(),
            );
            return None;
        }
        let Some(suffix) = parse_method_suffix(&type_args[0].node) else {
            self.push_error(
                type_args[0].span,
                "S06",
                format!(
                    "parse does not support {}; expected an integer or floating-point type",
                    type_args[0].node
                ),
            );
            return None;
        };
        let receiver_value_ty = receiver
            .as_ref()
            .map(|ty| self.resolve_type_aliases(ty))
            .map(|ty| match ty {
                TypeKind::Ref { inner } | TypeKind::MutRef { inner } => {
                    self.resolve_type_aliases(&inner.node)
                }
                other => other,
            });
        let prefix = match &receiver_value_ty {
            Some(ty) if self.is_checked_owned_string(ty) => self
                .checked_string_abi
                .as_ref()
                .unwrap()
                .declaration
                .name
                .as_str(),
            Some(ty) if is_string_view_type(ty) => "str",
            Some(ty) => {
                self.push_error(span, "S06", format!("parse is not available on {}", ty));
                return None;
            }
            None => return None,
        };
        let target = format!("{prefix}.parse_{suffix}");
        let Some(symbol) = self.resolve_for_read(&target) else {
            self.push_error(
                span,
                "S07",
                format!("checked parser `{target}` is unavailable"),
            );
            return None;
        };
        let from = self
            .current_function
            .last()
            .cloned()
            .unwrap_or_else(|| "__program__".to_string());
        self.add_dependency_edge(DependencyKind::Call, &from, &target);
        symbol.ty
    }

    /// Integers of different signedness do not mix implicitly (types.md,
    /// "Conversions"): `u64 == i64` or `usize + i32` would otherwise compare
    /// or compute with one side reinterpreted. An integer literal takes the
    /// type of the other operand, and a shift count's type is independent.
    fn check_binary_signedness(
        &mut self,
        span: Span,
        op: &BinOpKind,
        left: &Expr,
        right: &Expr,
        left_eval: &ExprEval,
        right_eval: &ExprEval,
    ) {
        if matches!(op, BinOpKind::Shl | BinOpKind::Shr | BinOpKind::AndAnd | BinOpKind::OrOr | BinOpKind::Pow) {
            return;
        }
        let (Some(left_ty), Some(right_ty)) = (&left_eval.ty, &right_eval.ty) else {
            return;
        };
        let operand = |ty: &TypeKind| match self.resolve_type_aliases(ty) {
            TypeKind::Ref { inner } | TypeKind::MutRef { inner } => {
                self.resolve_type_aliases(&inner.node)
            }
            other => other,
        };
        let (left_ty, right_ty) = (operand(left_ty), operand(right_ty));
        // `&`, `|` and `^` take integer pairs or bool pairs: `6 & true` would
        // mix a 0/1 bool into integer bits (and `true ^ 3` makes a bool 2).
        if matches!(op, BinOpKind::BitAnd | BinOpKind::BitOr | BinOpKind::BitXor)
            && ((matches!(left_ty, TypeKind::Bool) && Self::is_integer(&right_ty))
                || (Self::is_integer(&left_ty) && matches!(right_ty, TypeKind::Bool)))
        {
            let symbol = match op {
                BinOpKind::BitAnd => "&",
                BinOpKind::BitOr => "|",
                _ => "^",
            };
            self.push_error(
                span,
                "S06",
                format!("`{symbol}` requires integer pairs or bool pairs, got {left_ty} and {right_ty}"),
            );
            return;
        }
        if crate::evaluation::is_integer_literal_expression(left)
            || crate::evaluation::is_integer_literal_expression(right)
            || !Self::is_integer(&left_ty)
            || !Self::is_integer(&right_ty)
        {
            return;
        }
        if Self::is_unsigned_integer(&left_ty) != Self::is_unsigned_integer(&right_ty) {
            self.push_error(
                span,
                "S01",
                format!(
                    "mixed signedness: {left_ty} and {right_ty}; convert one operand explicitly with `as`"
                ),
            );
        }
    }

    /// A C callback compares with another callback or with the null
    /// constant `0`, not with any integer: `c == i` over all `i` would read
    /// the code address in safe code (C20ff).
    fn check_callback_comparison(
        &mut self,
        span: Span,
        left: &Expr,
        left_eval: &ExprEval,
        right: &Expr,
        right_eval: &ExprEval,
    ) {
        // Through a reference too (`r == n` with `r: &CB`).
        let is_callback = |checker: &Self, ty: &Option<TypeKind>| {
            ty.as_ref().is_some_and(|ty| {
                let ty = match checker.resolve_type_aliases(ty) {
                    TypeKind::Ref { inner } | TypeKind::MutRef { inner } => checker.resolve_type_aliases(&inner.node),
                    ty => ty,
                };
                matches!(ty, TypeKind::CFn { .. })
            })
        };
        // An integer through a reference too (`c == i` with `i: &u64`).
        let is_integer = |checker: &Self, ty: &Option<TypeKind>| {
            ty.as_ref().is_some_and(|ty| {
                let ty = match checker.resolve_type_aliases(ty) {
                    TypeKind::Ref { inner } | TypeKind::MutRef { inner } => checker.resolve_type_aliases(&inner.node),
                    ty => ty,
                };
                Self::is_integer(&ty)
            })
        };
        for (callback, other, other_eval) in [(left_eval, right, right_eval), (right_eval, left, left_eval)] {
            if is_callback(self, &callback.ty)
                && is_integer(self, &other_eval.ty)
                && !Self::is_zero_literal(other)
            {
                self.push_error(
                    span,
                    "S06",
                    "a C callback compares only with another callback or the null constant `0`"
                        .to_string(),
                );
                return;
            }
        }
    }

    /// A `*T`, a C callback, or a fixed array of them: the types a null
    /// constant converts to.
    fn is_nullable_pointer(&self, ty: &TypeKind) -> bool {
        match self.resolve_type_aliases(ty) {
            TypeKind::RawPtr { .. } | TypeKind::CFn { .. } => true,
            TypeKind::Array { elem_ty, .. } => self.is_nullable_pointer(&elem_ty.node),
            _ => false,
        }
    }

    /// Whether `expr` is a null constant (`0`, or an array literal of them)
    /// for some pointer type.
    fn is_null_constant(expr: &Expr) -> bool {
        match &expr.node {
            ExprKind::ArrayLit(elems) => !elems.is_empty() && elems.iter().all(Self::is_null_constant),
            ExprKind::Group(inner) => Self::is_null_constant(inner),
            // `if b { 0 } else { 0 }`: every arm is one.
            ExprKind::Match { arms, .. } => {
                !arms.is_empty() && arms.iter().all(|arm| Self::is_null_constant(&arm.expr))
            }
            _ => Self::is_zero_literal(expr),
        }
    }

    /// The literal `0` (also `(0)`, `-0`): the null constant. Folded
    /// expressions are not, since `((1 << 63) >> 62) >> 2` is `0` in
    /// unbounded arithmetic and `-1` at run time.
    fn is_zero_literal(expr: &Expr) -> bool {
        match &expr.node {
            ExprKind::Literal(Literal::Int(value)) => *value == 0,
            ExprKind::Group(inner) | ExprKind::Unary { op: UnaryOpKind::Neg, expr: inner } => {
                Self::is_zero_literal(inner)
            }
            _ => false,
        }
    }

    /// Whether `expr` is the null constant of `ty`: `0` for a `*T` or a C
    /// callback, an array literal of as many null constants for an array.
    fn null_constant_fits(&self, expr: &Expr, ty: &TypeKind) -> bool {
        match (self.resolve_type_aliases(ty), &expr.node) {
            (_, ExprKind::Group(inner)) => self.null_constant_fits(inner, ty),
            (_, ExprKind::Match { arms, .. }) => {
                !arms.is_empty() && arms.iter().all(|arm| self.null_constant_fits(&arm.expr, ty))
            }
            (TypeKind::RawPtr { .. } | TypeKind::CFn { .. }, _) => Self::is_zero_literal(expr),
            (TypeKind::Array { elem_ty, len }, ExprKind::ArrayLit(elems)) => {
                u64::try_from(elems.len()).is_ok_and(|count| count == len)
                    && elems.iter().all(|elem| self.null_constant_fits(elem, &elem_ty.node))
            }
            _ => false,
        }
    }

    /// The type a null constant takes beside a pointer: an arm or an array
    /// element `0` (or `[0, 0]`) next to a `*T`, a C callback (or an array
    /// of them) is that pointer type.
    fn null_constant_beside_pointer(&self, expr: &Expr, ty: &TypeKind, pointer: Option<&TypeKind>) -> TypeKind {
        if let Some(pointer) = pointer
            && self.is_nullable_pointer(pointer)
            && self.null_constant_fits(expr, pointer)
        {
            return pointer.clone();
        }
        ty.clone()
    }

    pub(super) fn infer_binary_type(
        &mut self,
        span: Span,
        op: &BinOpKind,
        left: &Option<TypeKind>,
        right: &Option<TypeKind>,
    ) -> Option<TypeKind> {
        // Resolve aliases before interpreting reference representation.
        let mut operand_type = |ty: &TypeKind| {
            let ty = self.resolve_type_aliases(ty);
            if matches!(
                op,
                BinOpKind::Add | BinOpKind::Sub | BinOpKind::Mul | BinOpKind::Div | BinOpKind::Mod
            ) && Self::arithmetic_string_load(&ty).is_some()
            {
                TypeKind::Str
            } else {
                self.checked_string_operand_type(ty)
            }
        };
        let left = left.as_ref().map(&mut operand_type);
        let right = right.as_ref().map(operand_type);
        match op {
            // Pointer arithmetic: `p + n` / `p - n` offsets by bytes and
            // keeps the pointer type; `p - q` of two pointers keeps `p`'s.
            BinOpKind::Add | BinOpKind::Sub
                if matches!(&left, Some(TypeKind::RawPtr { .. }))
                    && right.as_ref().is_some_and(|r| Self::is_integer(r)) =>
            {
                left.clone()
            }
            BinOpKind::Add | BinOpKind::Sub | BinOpKind::Mul | BinOpKind::Div | BinOpKind::Mod => {
                match (&left, &right) {
                    (Some(l), Some(r)) if self.types_compatible(l, r) => {
                        // Integer division and remainder lower to an implicit panic guard.
                        // Record that hidden call so whole-program dead-code elimination keeps
                        // the prelude panic path reachable from the current function.
                        // A symbolic numeric parameter can specialize to an integer.
                        // Checked integer + - * panic on overflow too.
                        if (matches!(op, BinOpKind::Div | BinOpKind::Mod) && !Self::is_float(l))
                            || (matches!(op, BinOpKind::Add | BinOpKind::Sub | BinOpKind::Mul)
                                && Self::is_integer(l))
                        {
                            self.require_language_panic();
                        }
                        // Of two widths the result has the wider one, in
                        // either order (D-051).
                        Some(if Self::is_wider_integer(r, l) { r.clone() } else { l.clone() })
                    }
                    (Some(l), Some(r)) => {
                        self.push_error(
                            span,
                            "S01",
                            format!("type mismatch in binary op: {} vs {}", l, r),
                        );
                        None
                    }
                    (Some(l), None) => Some(l.clone()),
                    (None, Some(r)) => Some(r.clone()),
                    (None, None) => None,
                }
            }
            // Pointers compare with pointers of either access and with
            // integers (`p == 0`, the null constant); so do C callbacks
            // (`c == 0`), which integers do not otherwise convert to.
            BinOpKind::EqEq | BinOpKind::NotEq
                if matches!(
                    (&left, &right),
                    (Some(TypeKind::RawPtr { .. }), Some(TypeKind::RawPtr { .. }))
                ) || matches!((&left, &right), (Some(TypeKind::RawPtr { .. } | TypeKind::CFn { .. }), Some(other))
                        | (Some(other), Some(TypeKind::RawPtr { .. } | TypeKind::CFn { .. })) if Self::is_integer(other)) =>
            {
                Some(TypeKind::Bool)
            }
            BinOpKind::EqEq | BinOpKind::NotEq => {
                if let (Some(l), Some(r)) = (&left, &right)
                    && ((!self.types_compatible(l, r))
                        || (self.is_checked_string(l) != self.is_checked_string(r)))
                {
                    self.push_error(
                        span,
                        "S01",
                        format!("type mismatch in binary op: {} vs {}", l, r),
                    );
                } else if let Some(handle) = [&left, &right]
                    .into_iter()
                    .flatten()
                    .find(|ty| self.equality_compares_handles(ty))
                {
                    // Struct and enum values are heap handles; `==` would compare
                    // addresses, so even `Kind.A == Kind.A` was false.
                    self.push_error(
                        span,
                        "S06",
                        format!(
                            "`==`/`!=` cannot compare {handle} values; use `match` or a comparison method"
                        ),
                    );
                }
                Some(TypeKind::Bool)
            }
            BinOpKind::Lt | BinOpKind::Gt | BinOpKind::LtEq | BinOpKind::GtEq => {
                if let (Some(l), Some(r)) = (&left, &right) {
                    let ordered = (Self::is_integer(l) && Self::is_integer(r))
                        || (Self::is_float(l) && Self::is_float(r))
                        || (self.is_checked_string(l) && self.is_checked_string(r))
                        || self.arithmetic_op_is_deferred(span);
                    if !ordered {
                        self.push_error(
                            span,
                            "S06",
                            format!("ordering requires numbers or strings, got {} and {}", l, r),
                        );
                    }
                }
                Some(TypeKind::Bool)
            }
            BinOpKind::AndAnd | BinOpKind::OrOr => {
                if let Some(l) = &left
                    && !matches!(l, TypeKind::Bool | TypeKind::Error)
                    && !Self::is_integer(l)
                {
                    self.push_error(
                        span,
                        "S06",
                        format!("logical op requires bool or integer, got {}", l),
                    );
                }

                if let Some(r) = &right
                    && !matches!(r, TypeKind::Bool | TypeKind::Error)
                    && !Self::is_integer(r)
                {
                    self.push_error(
                        span,
                        "S06",
                        format!("logical op requires bool or integer, got {}", r),
                    );
                }

                Some(TypeKind::Bool)
            }
            BinOpKind::BitAnd | BinOpKind::BitOr | BinOpKind::BitXor => match (&left, &right) {
                // The bits of the wider operand need its type: `a | b` of
                // `a: u8` and `b: u32` is a `u32` (plan C20jm).
                (Some(l), Some(r)) if Self::is_wider_integer(r, l) => Some(r.clone()),
                (Some(l), Some(r)) if self.types_compatible(l, r) => Some(l.clone()),
                // Reported with the operator's own rule (S06).
                (Some(TypeKind::Bool), Some(other)) | (Some(other), Some(TypeKind::Bool)) if Self::is_integer(other) => None,
                (Some(l), Some(r)) => {
                    self.push_error(
                        span,
                        "S01",
                        format!("type mismatch in binary op: {} vs {}", l, r),
                    );
                    None
                }
                (Some(l), None) => Some(l.clone()),
                (None, Some(r)) => Some(r.clone()),
                (None, None) => None,
            },
            BinOpKind::Shl | BinOpKind::Shr => match (&left, &right) {
                (Some(l), Some(r)) if self.types_compatible(l, r) => Some(l.clone()),
                (Some(l), Some(r)) => {
                    self.push_error(
                        span,
                        "S01",
                        format!("type mismatch in binary op: {} vs {}", l, r),
                    );
                    None
                }
                (Some(l), None) => Some(l.clone()),
                (None, Some(r)) => Some(r.clone()),
                (None, None) => None,
            },
            BinOpKind::Pow => match (&left, &right) {
                (Some(base), Some(exponent)) => power_result_type(base, exponent),
                _ => None,
            },
        }
    }

    pub(super) fn const_from_literal(lit: &Literal) -> Option<ConstValue> {
        match lit {
            Literal::Int(v) => Some(ConstValue::Int(*v as i64)),
            Literal::Float(v) => Some(ConstValue::Float(*v)),
            Literal::String(v) => Some(ConstValue::String(v.clone())),
            Literal::Bytes(_) => None,
            Literal::Bool(v) => Some(ConstValue::Bool(*v)),
        }
    }

    /// Wrap an integer constant to the width of its narrow integer type, as
    /// runtime arithmetic does (codegen `wrap_narrow_integer`).
    fn wrap_const_integer(&self, value: ConstValue, ty: Option<&TypeKind>) -> ConstValue {
        match (&value, ty.map(|ty| self.resolve_type_aliases(ty))) {
            (ConstValue::Int(_), Some(ty)) if Self::is_integer(&ty) => {
                Self::const_numeric_cast(value.clone(), &ty, &ty).unwrap_or(value)
            }
            _ => value,
        }
    }

    pub(super) fn const_from_unary(op: &UnaryOpKind, value: ConstValue) -> Option<ConstValue> {
        match (op, value) {
            (UnaryOpKind::Neg, ConstValue::Int(v)) => Some(ConstValue::Int(v.wrapping_neg())),
            (UnaryOpKind::Neg, ConstValue::Float(v)) => Some(ConstValue::Float(-v)),
            (UnaryOpKind::Not, ConstValue::Bool(v)) => Some(ConstValue::Bool(!v)),
            _ => None,
        }
    }

    pub(super) fn const_from_binary(
        op: &BinOpKind,
        left: &ConstValue,
        right: &ConstValue,
        left_ty: Option<&TypeKind>,
    ) -> Option<ConstValue> {
        let unsigned = left_ty.is_some_and(|ty| {
            matches!(
                ty,
                TypeKind::Uint8
                    | TypeKind::Uint16
                    | TypeKind::Uint32
                    | TypeKind::Uint64
                    | TypeKind::Usize
            )
        });
        match (op, left, right) {
            (BinOpKind::Add, ConstValue::Int(a), ConstValue::Int(b)) => {
                Some(ConstValue::Int(a.wrapping_add(*b)))
            }
            (BinOpKind::Sub, ConstValue::Int(a), ConstValue::Int(b)) => {
                Some(ConstValue::Int(a.wrapping_sub(*b)))
            }
            (BinOpKind::Mul, ConstValue::Int(a), ConstValue::Int(b)) => {
                Some(ConstValue::Int(a.wrapping_mul(*b)))
            }
            (BinOpKind::Div, ConstValue::Int(a), ConstValue::Int(b)) if *b != 0 => {
                if unsigned {
                    Some(ConstValue::Int(((*a as u64) / (*b as u64)) as i64))
                } else {
                    Some(ConstValue::Int(a.wrapping_div(*b)))
                }
            }
            (BinOpKind::Mod, ConstValue::Int(a), ConstValue::Int(b)) if *b != 0 => {
                if unsigned {
                    Some(ConstValue::Int(((*a as u64) % (*b as u64)) as i64))
                } else {
                    Some(ConstValue::Int(a.wrapping_rem(*b)))
                }
            }

            (BinOpKind::Add, ConstValue::Float(a), ConstValue::Float(b)) => {
                Some(ConstValue::Float(a + b))
            }
            (BinOpKind::Sub, ConstValue::Float(a), ConstValue::Float(b)) => {
                Some(ConstValue::Float(a - b))
            }
            (BinOpKind::Mul, ConstValue::Float(a), ConstValue::Float(b)) => {
                Some(ConstValue::Float(a * b))
            }
            (BinOpKind::Div, ConstValue::Float(a), ConstValue::Float(b)) if *b != 0.0 => {
                Some(ConstValue::Float(a / b))
            }
            (BinOpKind::Mod, ConstValue::Float(a), ConstValue::Float(b)) if *b != 0.0 => {
                Some(ConstValue::Float(a % b))
            }

            (BinOpKind::Add, ConstValue::String(a), ConstValue::String(b)) => {
                Some(ConstValue::String(format!("{}{}", a, b)))
            }

            (BinOpKind::Lt, ConstValue::Int(a), ConstValue::Int(b)) => {
                Some(ConstValue::Bool(if unsigned {
                    (*a as u64) < (*b as u64)
                } else {
                    a < b
                }))
            }
            (BinOpKind::Gt, ConstValue::Int(a), ConstValue::Int(b)) => {
                Some(ConstValue::Bool(if unsigned {
                    (*a as u64) > (*b as u64)
                } else {
                    a > b
                }))
            }
            (BinOpKind::LtEq, ConstValue::Int(a), ConstValue::Int(b)) => {
                Some(ConstValue::Bool(if unsigned {
                    (*a as u64) <= (*b as u64)
                } else {
                    a <= b
                }))
            }
            (BinOpKind::GtEq, ConstValue::Int(a), ConstValue::Int(b)) => {
                Some(ConstValue::Bool(if unsigned {
                    (*a as u64) >= (*b as u64)
                } else {
                    a >= b
                }))
            }
            (BinOpKind::Lt, ConstValue::Float(a), ConstValue::Float(b)) => {
                Some(ConstValue::Bool(a < b))
            }
            (BinOpKind::Gt, ConstValue::Float(a), ConstValue::Float(b)) => {
                Some(ConstValue::Bool(a > b))
            }
            (BinOpKind::LtEq, ConstValue::Float(a), ConstValue::Float(b)) => {
                Some(ConstValue::Bool(a <= b))
            }
            (BinOpKind::GtEq, ConstValue::Float(a), ConstValue::Float(b)) => {
                Some(ConstValue::Bool(a >= b))
            }

            (BinOpKind::EqEq, a, b) => Some(ConstValue::Bool(a == b)),
            (BinOpKind::NotEq, a, b) => Some(ConstValue::Bool(a != b)),

            (BinOpKind::BitAnd, ConstValue::Int(a), ConstValue::Int(b)) => {
                Some(ConstValue::Int(a & b))
            }
            (BinOpKind::BitOr, ConstValue::Int(a), ConstValue::Int(b)) => {
                Some(ConstValue::Int(a | b))
            }
            (BinOpKind::BitXor, ConstValue::Int(a), ConstValue::Int(b)) => {
                Some(ConstValue::Int(a ^ b))
            }
            (BinOpKind::Shl, ConstValue::Int(a), ConstValue::Int(b)) => {
                Some(ConstValue::Int(a.wrapping_shl((*b as u64 & 63) as u32)))
            }
            (BinOpKind::Shr, ConstValue::Int(a), ConstValue::Int(b)) => {
                Some(ConstValue::Int(if unsigned {
                    (*a as u64).wrapping_shr((*b as u64 & 63) as u32) as i64
                } else {
                    a.wrapping_shr((*b as u64 & 63) as u32)
                }))
            }
            (BinOpKind::BitAnd, ConstValue::Bool(a), ConstValue::Bool(b)) => {
                Some(ConstValue::Bool(*a && *b))
            }
            (BinOpKind::BitOr, ConstValue::Bool(a), ConstValue::Bool(b)) => {
                Some(ConstValue::Bool(*a || *b))
            }
            (BinOpKind::BitXor, ConstValue::Bool(a), ConstValue::Bool(b)) => {
                Some(ConstValue::Bool(*a ^ *b))
            }

            (BinOpKind::AndAnd, ConstValue::Bool(a), ConstValue::Bool(b)) => {
                Some(ConstValue::Bool(*a && *b))
            }
            (BinOpKind::OrOr, ConstValue::Bool(a), ConstValue::Bool(b)) => {
                Some(ConstValue::Bool(*a || *b))
            }

            _ => None,
        }
    }

    pub(super) fn annotate_expr(
        &mut self,
        expr: &Expr,
        eval: &ExprEval,
        reachable: bool,
        resolved_fn: Option<String>,
    ) {
        let resolved_binding = resolved_fn
            .as_deref()
            .and_then(|name| self.resolved_binding_for_name(name))
            .or_else(|| match &expr.node {
                ExprKind::Ident(name) => self.resolved_binding_for_name(name),
                _ => None,
            });
        let foldable = eval.const_value.clone().filter(|_| self.can_elide_expression(expr));
        if self.current_generic_params.iter().any(|scope| !scope.is_empty()) {
            let binders = self.current_generic_params.iter().flatten().cloned().collect();
            self.annotation_binders
                .insert((expr.span.start, expr.span.end), binders);
        }
        // Checked again (another specialization), it has a type of its own.
        self.untyped_shifts.remove(&(expr.span.start, expr.span.end));
        self.annotated_exprs.push(ExprAnnotation {
            span: expr.span,
            binding_span: binding_occurrence_span(expr, resolved_binding.as_ref()),
            ty: eval.ty.clone(),
            const_value: foldable.clone(),
            reachable,
            resolved_fn,
            resolved_global: None,
            resolved_binding,
            auto_deref: false,
            c_abi_function: false,
            dyn_coercion: None,
            slice_coercion: None,
            exclusive_view_lend: false,
            shared_exclusive_read: false,
            inferred_type_args: Vec::new(),
        });

        if let Some(value) = &foldable {
            self.constant_evaluations.push(ConstantEvaluation {
                span: expr.span,
                value: value.clone(),
            });
        }
    }

    fn resolved_binding_for_name(&self, name: &str) -> Option<ResolvedBinding> {
        let symbol = self.resolve_symbol(name)?;
        (symbol.span.end > symbol.span.start).then(|| ResolvedBinding {
            name: name.to_string(),
            span: symbol.span,
            kind: symbol.kind,
        })
    }

    fn annotate_foreign_global_expr(
        &mut self,
        expr: &Expr,
        eval: &ExprEval,
        reachable: bool,
        resolved_global: String,
    ) {
        let resolved_binding = self.resolved_binding_for_name(&resolved_global);
        self.annotated_exprs.push(ExprAnnotation {
            span: expr.span,
            binding_span: binding_occurrence_span(expr, resolved_binding.as_ref()),
            ty: eval.ty.clone(),
            const_value: None,
            reachable,
            resolved_fn: None,
            resolved_global: Some(resolved_global),
            resolved_binding,
            auto_deref: false,
            c_abi_function: false,
            dyn_coercion: None,
            slice_coercion: None,
            exclusive_view_lend: false,
            shared_exclusive_read: false,
            inferred_type_args: Vec::new(),
        });
    }

    /// Known arithmetic reference operands load independently of a symbolic peer.
    fn mark_arithmetic_operand_autoderef(&mut self, expr: &Expr, ty: Option<&TypeKind>) {
        if let Some(ty) = ty {
            let resolved = self.resolve_type_aliases(ty);
            if matches!(resolved, TypeKind::Ref { .. } | TypeKind::MutRef { .. }) {
                let loaded = self.checked_string_operand_type(resolved.clone());
                if Self::is_integer(&loaded)
                    || Self::is_float(&loaded)
                    || matches!(
                        loaded,
                        TypeKind::Str | TypeKind::Bool | TypeKind::RawPtr { .. }
                    )
                    || self.is_checked_owned_string(&loaded)
                    || Self::arithmetic_string_load(&resolved).is_some()
                {
                    self.mark_auto_deref(expr);
                }
            }
        }
    }

    /// Update the most recent annotation for `expr` to enable codegen auto-deref.
    /// The stored type is collapsed to the value type so codegen loads the right size.
    fn mark_auto_deref(&mut self, expr: &Expr) {
        if let Some(index) = self
            .annotated_exprs
            .iter()
            .rposition(|ann| ann.span == expr.span)
        {
            if self.annotated_exprs[index].auto_deref {
                return;
            }
            if let Some(ty) = self.annotated_exprs[index].ty.clone() {
                let resolved = self.resolve_type_aliases(&ty);
                let (ty, load) = if let Some(load) = Self::arithmetic_string_load(&resolved) {
                    (TypeKind::Str, load)
                } else {
                    let load = matches!(resolved, TypeKind::Ref { .. } | TypeKind::MutRef { .. });
                    (self.checked_string_operand_type(resolved), load)
                };
                self.annotated_exprs[index].ty = Some(ty);
                self.annotated_exprs[index].auto_deref = load;
            }
        }
    }

    /// Check type compatibility and mark the expression for auto-deref when a
    /// reference to a value-like type is used where the value type is expected.
    /// `for value : array` over a prelude `Array[T]` calls `len` with `get`
    /// (copyable elements) or `remove` (owning elements, moved out one by
    /// one). A borrowed array cannot give up owning elements.
    fn record_array_loop(&mut self, iterable: &Expr, iterable_ty: Option<&TypeKind>, element: &TypeKind) {
        let borrowed = matches!(
            iterable_ty.map(|ty| self.resolve_type_aliases(ty)),
            Some(TypeKind::Ref { .. } | TypeKind::MutRef { .. })
        );
        let owning = self.bc_is_move_type(&self.resolve_type_aliases(element));
        if borrowed && owning {
            self.push_error(
                iterable.span,
                "S10",
                format!(
                    "cannot iterate over borrowed `Array[{element}]`: its elements are not `Copy`, so they cannot be copied out of a borrowed array; iterate by index with `get_ref(i)`, iterate the array by value (consuming it), or make `{element}` `Copy` when its fields are"
                ),
            );
        }
        let from = self
            .current_function
            .last()
            .cloned()
            .unwrap_or_else(|| "__program__".to_string());
        let arguments = vec![element.clone()];
        for method in ["len", "index", "remove"] {
            let generic = format!("Array.{method}");
            let target = mangle_monomorphized(&generic, &arguments);
            let generic_params = self.generic_params_for_function(&generic);
            self.record_specialization_layout(&generic, &generic_params, &arguments);
            if !self.has_monomorphization(&generic, &arguments, &target) {
                self.monomorphizations.push(MonomorphizationInfo {
                    fn_name: generic,
                    type_args: arguments.clone(),
                    mangled_name: target.clone(),
                });
            }
            self.add_dependency_edge(DependencyKind::Call, &from, &target);
        }
    }

    /// Keep the prelude panic path reachable from the current function for
    /// operations that may panic implicitly (checked integer arithmetic).
    pub(super) fn require_language_panic(&mut self) {
        let Some(panic) = self.runtime_panic_name.clone() else {
            // Without a selected runtime panic, language panics trap.
            return;
        };
        let from = self
            .current_function
            .last()
            .cloned()
            .unwrap_or_else(|| "__program__".to_string());
        self.add_dependency_edge(DependencyKind::Call, &from, &panic);
    }

    /// An arm of a `match`/`if` receiver whose concrete value was converted
    /// to `dyn` (plan C20hx): a local's value would have two owners.
    fn converted_dyn_arm(&self, object: &Expr) -> Option<Span> {
        let ExprKind::Match { arms, .. } = &ungrouped_expr(object).node else {
            return None;
        };
        arms.iter().find_map(|arm| {
            let value = ungrouped_expr(&arm.expr);
            let converted = self.annotated_exprs.iter().any(|annotation| {
                (annotation.span == value.span || annotation.span == arm.expr.span) && annotation.dyn_coercion.is_some()
            });
            // A fresh value moves into the trait object; a place would keep it.
            let fresh = matches!(
                value.node,
                ExprKind::StructInit { .. } | ExprKind::Call { .. } | ExprKind::MethodCall { .. }
            );
            if converted && !fresh { Some(value.span) } else { self.converted_dyn_arm(value) }
        })
    }

    /// An arm of a `match`/`if` that yields an owning part of a value with a
    /// `free` hook, with that value's type name: a field of a pattern binding
    /// or a binding inside the type's own pattern. The hook destroys the
    /// whole value with the arm, so the arm's value is freed. `bound` holds
    /// the bindings of the enclosing arms and the hooked type each is a part
    /// of.
    fn hooked_part_arm(&self, object: &Expr, bound: &[(String, Option<String>)]) -> Option<(Span, String)> {
        let value = ungrouped_expr(object);
        if let ExprKind::Match { scrutinee, arms } = &value.node {
            return arms.iter().find_map(|arm| {
                let names = crate::parser::ast::collect_pattern_bindings(std::slice::from_ref(&arm.pattern));
                if names.is_empty() && bound.is_empty() {
                    return self.hooked_part_arm(&arm.expr, bound);
                }
                let mut hooked = std::collections::BTreeMap::new();
                if !names.is_empty() {
                    let matched = self.annotated_type_at(ungrouped_expr(scrutinee).span);
                    self.bc_hooked_pattern_bindings(&arm.pattern, matched.as_ref(), None, &mut hooked);
                }
                let mut bound = bound.to_vec();
                bound.extend(names.into_iter().map(|name| {
                    let owner = hooked.get(&name).cloned();
                    (name, owner)
                }));
                self.hooked_part_arm(&arm.expr, &bound)
            });
        }
        let mut root = value;
        while let ExprKind::Field { object, .. } = &root.node {
            root = ungrouped_expr(object);
        }
        let ExprKind::Ident(name) = &root.node else {
            return None;
        };
        let (_, owner) = bound.iter().rev().find(|(binding, _)| binding == name)?;
        let mut hooked = owner.clone();
        let mut place = value;
        while let ExprKind::Field { object, .. } = &place.node {
            place = ungrouped_expr(object);
            let Some(TypeKind::Named { name, .. }) = self.annotated_type_at(place.span) else {
                return None;
            };
            if self.consuming_receiver_methods.contains(&format!("{name}.free")) {
                hooked = Some(name);
            }
        }
        let owner = hooked?;
        self.annotated_type_at(value.span)
            .is_some_and(|ty| self.bc_is_move_type(&ty))
            .then_some((value.span, owner))
    }

    /// The resolved type analysis recorded for the expression at `span`.
    fn annotated_type_at(&self, span: Span) -> Option<TypeKind> {
        self.annotated_exprs
            .iter()
            .rev()
            .find(|annotation| annotation.span == span && annotation.ty.is_some())
            .and_then(|annotation| annotation.ty.as_ref())
            .map(|ty| self.resolve_type_aliases(ty))
    }

    /// Trait bounds visible in the current function: its own and, in an impl
    /// method, those of the generic type it belongs to.
    fn current_generic_bounds(&self) -> Vec<(String, String)> {
        let Some(function) = self.current_function.last() else {
            return Vec::new();
        };
        self.bounds_of_callable(function)
    }

    /// The bounds of `function`'s type parameters: its own, and those of the
    /// type its impl belongs to. The type's bounds name the type's own
    /// parameters; in `impl C[Y, X]` of `struct C[X: Copy, Y]` it is `Y`
    /// that is `Copy`, and a bound on a concrete argument names no
    /// parameter at all.
    pub(super) fn bounds_of_callable(&self, function: &str) -> Vec<(String, String)> {
        let mut bounds = self.generic_bounds.get(function).cloned().unwrap_or_default();
        let Some((owner, _)) = function.rsplit_once('.') else {
            return bounds;
        };
        let Some(owner_bounds) = self
            .generic_bounds
            .get(owner)
            .or_else(|| self.generic_bounds.get(owner.rsplit('.').next().unwrap_or(owner)))
        else {
            return bounds;
        };
        let declared = self.declared_type_parameters(owner).cloned().unwrap_or_default();
        let Some(TypeKind::Named { type_args, .. }) = self.method_impl_targets.get(function) else {
            bounds.extend(owner_bounds.iter().cloned());
            return bounds;
        };
        if type_args.len() != declared.len() {
            bounds.extend(owner_bounds.iter().cloned());
            return bounds;
        }
        let binders = self.impl_generic_params.get(function).cloned().unwrap_or_default();
        let arguments: std::collections::HashMap<String, TypeKind> =
            declared.into_iter().zip(type_args.iter().map(|argument| argument.node.clone())).collect();
        for (param, bound) in owner_bounds {
            if let Some(TypeKind::Named { name, type_args }) = arguments.get(param)
                && type_args.is_empty()
                && binders.contains(name)
            {
                bounds.push((name.clone(), self.instantiate_bound(bound, &arguments)));
            }
        }
        bounds
    }

    /// `x.method()` where `x: T` and `T` has trait bounds: the method comes
    /// from a bound trait (its return type), or it is an error. `None` when
    /// the receiver is not a bounded generic parameter.
    /// The bound signature `bounded_generic_method` resolved `method` of a
    /// bounded type parameter to, with `Self` replaced by that parameter.
    fn bounded_generic_signature(
        &self,
        receiver: Option<&TypeKind>,
        method: &str,
    ) -> Option<super::TraitMethodSignature> {
        let receiver = receiver.map(|ty| match self.resolve_type_aliases(ty) {
            TypeKind::Ref { inner } | TypeKind::MutRef { inner } => inner.node.clone(),
            other => other,
        })?;
        let TypeKind::Named { name: param, type_args } = &receiver else {
            return None;
        };
        if !type_args.is_empty()
            || !self.current_generic_params.iter().any(|scope| scope.contains(param))
        {
            return None;
        }
        let mut signature = self
            .current_generic_bounds()
            .into_iter()
            .filter(|(bounded, _)| bounded == param)
            .find_map(|(_, bound)| self.bound_trait_signatures(&bound)?.get(method).cloned())?;
        signature.params = signature
            .params
            .iter()
            .map(|ty| substitute_self_type(ty, &receiver))
            .collect();
        signature.return_ty = substitute_self_type(&signature.return_ty, &receiver);
        Some(signature)
    }

    /// Check the arguments of a call through a bound (`c.get(i)`, `c[i]`)
    /// against the bound's signature: they were not checked, so `c.get("x")`
    /// passed a `str` where the implementation reads a `usize` (plan C20ce).
    fn check_bound_call_arguments(
        &mut self,
        receiver: Option<&TypeKind>,
        method: &str,
        args: &[Expr],
        evals: &[ExprEval],
        span: Span,
        operator: bool,
    ) {
        let Some(signature) = self.bounded_generic_signature(receiver, method) else {
            return;
        };
        // A method generic over its own parameters is checked per instance.
        if !signature.generic_params.is_empty() {
            return;
        }
        let params = &signature.params[usize::from(signature.has_explicit_receiver).min(signature.params.len())..];
        if params.len() != args.len() {
            self.push_error(
                span,
                "S08",
                format!("`{method}` expects {} argument(s), got {}", params.len(), args.len()),
            );
            return;
        }
        for (index, ((argument, eval), expected)) in args.iter().zip(evals).zip(params).enumerate() {
            // `c[i]`: any integer indexes a 64-bit integer parameter, as for
            // a concrete receiver (plan C20gc).
            if operator
                && matches!(
                    self.resolve_type_aliases(expected),
                    TypeKind::Int64 | TypeKind::Uint64 | TypeKind::Isize | TypeKind::Usize
                )
                && eval.ty.as_ref().is_some_and(|actual| Self::is_integer(&self.resolve_type_aliases(actual)))
                && crate::evaluation::integer_literal_value(argument).is_none()
            {
                continue;
            }
            // An index of a type parameter is checked per instance (plan C20ir).
            if operator
                && let Some(actual) = &eval.ty
                && self.is_bare_type_parameter(actual)
                && matches!(
                    self.resolve_type_aliases(expected),
                    TypeKind::Int64 | TypeKind::Uint64 | TypeKind::Isize | TypeKind::Usize
                )
            {
                self.defer_value_use(argument.span, ValueUse::Index, expected, actual);
                continue;
            }
            if let Some(actual) = &eval.ty
                && !self.check_argument_compat(argument, expected, actual)
            {
                self.push_error(
                    self.written_argument_span(argument),
                    "S08",
                    format!("arg {}: expected {expected}, got {actual}{}", index + 1, self.dyn_impl_target_note(expected, actual)),
                );
            }
        }
    }

    /// Whether a method receiver is a value of (or one reference to) a type
    /// parameter of the enclosing declaration.
    fn is_generic_receiver(&self, receiver: Option<&TypeKind>) -> bool {
        let Some(receiver) = receiver.map(|ty| self.behind_references(ty)) else {
            return false;
        };
        matches!(&receiver, TypeKind::Named { name, type_args } if type_args.is_empty()
            && self.current_generic_params.iter().any(|scope| scope.contains(name)))
    }

    /// The value that `ty` reaches through every reference level: `T` of
    /// `&&T`. A method call reads its receiver there (plan C20ha, C20jf).
    fn behind_references(&self, ty: &TypeKind) -> TypeKind {
        let mut ty = self.resolve_type_aliases(ty);
        while let TypeKind::Ref { inner } | TypeKind::MutRef { inner } = ty {
            ty = self.resolve_type_aliases(&inner.node);
        }
        ty
    }

    /// A `dyn` value behind more than one reference (`&&dyn Trait`).
    fn is_nested_trait_object(&self, ty: &TypeKind) -> bool {
        let (TypeKind::Ref { inner } | TypeKind::MutRef { inner }) = self.resolve_type_aliases(ty) else {
            return false;
        };
        matches!(self.resolve_type_aliases(&inner.node), TypeKind::Ref { .. } | TypeKind::MutRef { .. })
            && matches!(self.behind_references(&inner.node), TypeKind::Dyn { .. })
    }

    fn bounded_generic_method(
        &mut self,
        receiver: Option<&TypeKind>,
        method: &str,
        span: Span,
    ) -> Option<Option<TypeKind>> {
        let receiver = self.behind_references(receiver?);
        let TypeKind::Named { name: param, type_args } = &receiver else {
            return None;
        };
        if !type_args.is_empty()
            || !self.current_generic_params.iter().any(|scope| scope.contains(param))
        {
            return None;
        }
        let bounds: Vec<String> = self
            .current_generic_bounds()
            .into_iter()
            .filter(|(bounded, _)| bounded == param)
            .map(|(_, bound)| bound)
            .collect();
        if bounds.is_empty() {
            self.push_error(
                span,
                "S04",
                format!(
                    "no method `{method}` on `{param}`: add a trait bound such as `{param}: Trait` that declares it"
                ),
            );
            return Some(None);
        }
        for bound in &bounds {
            if let Some(signature) = self
                .bound_trait_signatures(bound)
                .and_then(|methods| methods.get(method).cloned())
            {
                // `x.next()` of `x: &X` returns the `X` that `&Self` means.
                let receiver = TypeKind::Named { name: param.clone(), type_args: Vec::new() };
                let result = substitute_self_type(&signature.return_ty, &receiver);
                let by_value = !signature.has_explicit_receiver
                    || !signature.params.first().is_some_and(|ty| {
                        matches!(
                            self.resolve_type_aliases(ty),
                            TypeKind::Ref { .. } | TypeKind::MutRef { .. }
                        )
                    });
                if by_value {
                    self.consuming_bound_calls.insert((span.start, span.end));
                } else if signature
                    .params
                    .first()
                    .is_some_and(|ty| matches!(self.resolve_type_aliases(ty), TypeKind::MutRef { .. }))
                {
                    self.exclusive_bound_calls.insert((span.start, span.end));
                }
                self.bounded_trait_calls.insert((span.start, span.end));
                if let Some(function) = self.current_function.last().cloned() {
                    self.bound_method_calls
                        .entry(function)
                        .or_default()
                        .push((param.clone(), method.to_string()));
                }
                return Some(Some(result));
            }
        }
        self.push_error(
            span,
            "S04",
            format!(
                "no method `{method}` on `{param}`: its bounds ({}) do not declare it",
                bounds.join(" + ")
            ),
        );
        Some(None)
    }

    /// Every instantiation of a bounded generic function or type uses types
    /// that implement the bounds, and keeps the concrete trait methods its
    /// body calls (dependency edges). Runs before the specialization closure
    /// (diagnostics, used methods) and again after it, where it returns the
    /// specializations of generic impl methods that bounded calls need
    /// (`Holder.hash_code<P>` for `T = Holder[P]`) so the closure can run again.
    pub(super) fn check_generic_bound_instantiations(&mut self) -> bool {
        let known: HashSet<String> = self
            .monomorphizations
            .iter()
            .map(|mono| mono.mangled_name.clone())
            .collect();
        let mut added = Vec::new();
        let mut display_values: HashMap<String, Vec<TypeKind>> = HashMap::new();
        for (callable, _, ty) in &self.display_requirements {
            display_values.entry(callable.clone()).or_default().push(ty.clone());
        }
        for mono in self.monomorphizations.clone() {
            // Arguments naming a generic body's own parameters are checked
            // against that body's bounds; a global type of the same spelling
            // (a user `struct W`) must not be mistaken for them.
            if self.symbolic_specialization_names.contains(&mono.mangled_name) {
                continue;
            }
            let first_visit = self.bound_checked_monos.insert(mono.mangled_name.clone());
            let bounds = self.generic_bounds.get(&mono.fn_name).cloned().unwrap_or_default();
            let owner = mono.fn_name.rsplit_once('.').map(|(owner, _)| owner.to_string());
            let owner_bounds = owner
                .as_ref()
                .and_then(|owner| self.generic_bounds.get(owner))
                .cloned()
                .unwrap_or_default();
            if bounds.is_empty() && owner_bounds.is_empty() && !display_values.contains_key(&mono.fn_name) {
                continue;
            }
            let params = self.generic_params_for_function(&mono.fn_name);
            // A partly concrete impl (`impl It[i64, B]`) binds its parameters by
            // position in its target, not in `type_args` (plan C20gs).
            let substitution: std::collections::HashMap<String, TypeKind> = self
                .bc_specialization_substitution(&mono, self.method_impl_targets.get(&mono.fn_name))
                .unwrap_or_else(|| params.iter().cloned().zip(mono.type_args.iter().cloned()).collect());
            let concrete = |param: &str| substitution.get(param).cloned();
            if first_visit {
                // Report a violated bound at a call in user code when there is
                // one (`Channel.new` called with `T = str`), not at the
                // library declaration.
                let call_site = self
                    .annotated_exprs
                    .iter()
                    .filter(|annotation| {
                        annotation.resolved_fn.as_deref().is_some_and(|resolved| {
                            resolved == mono.mangled_name || resolved == mono.fn_name
                        }) && !self.is_library_span(annotation.span)
                    })
                    .map(|annotation| annotation.span)
                    .min_by_key(|span| span.start)
                    .or_else(|| {
                        // A static constructor (`Channel.new`) of a generic
                        // type: the first user expression of that instance.
                        let (owner, _) = mono.fn_name.rsplit_once('.')?;
                        let owner = owner.rsplit('.').next().unwrap_or(owner);
                        self.annotated_exprs
                            .iter()
                            .filter(|annotation| !self.is_library_span(annotation.span))
                            .filter(|annotation| match &annotation.ty {
                                Some(TypeKind::Named { name, type_args }) => {
                                    name.rsplit('.').next() == Some(owner)
                                        && type_args.len() == mono.type_args.len()
                                        && type_args.iter().zip(&mono.type_args).all(|(left, right)| left.node.to_string() == right.to_string())
                                }
                                _ => false,
                            })
                            .map(|annotation| annotation.span)
                            .min_by_key(|span| span.start)
                    });
                let span = call_site
                    .or_else(|| self.resolve_symbol(&mono.fn_name).map(|symbol| symbol.span))
                    .unwrap_or(Span::new(0, 0, 0, 0));
                for (param, bound) in &bounds {
                    if let Some(argument) = concrete(param) {
                        let bound = self.instantiate_bound(bound, &substitution);
                        self.check_bound(&argument, param, &bound, &mono.fn_name, span);
                    }
                }
                // The type's bounds name its own parameters, which the impl
                // may order, pin or name differently (`impl G[A, X]` of
                // `struct G[X: Sh, Y]`): they apply to the target's arguments.
                let declared = owner
                    .as_ref()
                    .and_then(|owner| self.declared_type_parameters(owner))
                    .cloned()
                    .unwrap_or_default();
                let owner_substitution: std::collections::HashMap<String, TypeKind> =
                    match self.method_impl_targets.get(&mono.fn_name) {
                        Some(TypeKind::Named { type_args, .. }) if type_args.len() == declared.len() => declared
                            .into_iter()
                            .zip(type_args.iter().map(|argument| substitute_type_kind(&argument.node, &substitution)))
                            .collect(),
                        _ => substitution.clone(),
                    };
                for (param, bound) in &owner_bounds {
                    if let Some(argument) = owner_substitution.get(param) {
                        let bound = self.instantiate_bound(bound, &owner_substitution);
                        self.check_bound(argument, param, &bound, &mono.fn_name, span);
                    }
                }
            }
            let mut calls: Vec<(TypeKind, String)> = self
                .bound_method_calls
                .get(&mono.fn_name)
                .into_iter()
                .flatten()
                .filter_map(|(param, method)| Some((concrete(param)?, method.clone())))
                .collect();
            // `"{x}"` of `x: T` calls the `to_string` of a type shown
            // through its `Display` (plan C20ic).
            calls.extend(
                display_values
                    .get(&mono.fn_name)
                    .into_iter()
                    .flatten()
                    .filter_map(|ty| self.shown_through_to_string(&substitute_type_kind(ty, &substitution)))
                    .map(|shown| (shown, "to_string".to_string())),
            );
            for (argument, method) in calls {
                let argument = self.resolve_type_aliases(&argument);
                if self.is_unresolved_type_parameter(&argument) {
                    continue;
                }
                let base = format!("{}.{method}", super::declare::type_kind_base_name(&argument));
                // `T = &W[i64]` calls `W.run` on the referenced instance, so
                // that instance's specialization is needed (as `base` names it).
                let target = match without_references(&argument) {
                    TypeKind::Named { type_args, .. }
                        if !type_args.is_empty()
                            // An impl for concrete arguments (`Q[i32]`) has no
                            // parameters, but its methods are specializations
                            // of its target too (plan C20hh).
                            && (!self.generic_params_for_function(&base).is_empty()
                                || matches!(self.method_impl_targets.get(&base), Some(TypeKind::Named { type_args, .. }) if !type_args.is_empty())) =>
                    {
                        let type_args: Vec<TypeKind> =
                            type_args.iter().map(|arg| arg.node.clone()).collect();
                        let mangled = mangle_monomorphized(&base, &type_args);
                        if !known.contains(&mangled)
                            && !added.iter().any(|mono: &MonomorphizationInfo| mono.mangled_name == mangled)
                        {
                            // Its internal ABI: without it code generation
                            // gave each parameter one slot, so a `str` passed
                            // as the impl's `T` lost its length (plan C20ba).
                            let parameters = self.generic_params_for_function(&base);
                            self.record_specialization_layout(&base, &parameters, &type_args);
                            added.push(MonomorphizationInfo {
                                fn_name: base.clone(),
                                type_args,
                                mangled_name: mangled.clone(),
                            });
                        }
                        mangled
                    }
                    _ => base.clone(),
                };
                self.resolve_for_read(&base);
                self.add_dependency_edge(DependencyKind::Call, &mono.mangled_name, &target);
            }
        }
        let grew = !added.is_empty();
        self.monomorphizations.extend(added);
        grew
    }

    /// An enum type in `ty` instantiated with a type argument that does not
    /// fit one slot, as (enum type, argument).
    fn multi_slot_enum_payload(&self, ty: &TypeKind, depth: usize) -> Option<(TypeKind, TypeKind)> {
        if depth > 16 {
            return None;
        }
        let resolved = self.resolve_type_aliases(ty);
        match &resolved {
            TypeKind::Named { name, type_args } => {
                if self.enums.contains_key(name.as_str()) {
                    for argument in type_args {
                        let argument = self.resolve_type_aliases(&argument.node);
                        if !matches!(argument, TypeKind::Error)
                            && !self.mentions_unresolved_type_parameter(&argument)
                            && crate::runtime_layout::runtime_value_layout(&argument)
                                .slot_count().is_none()
                        {
                            return Some((resolved.clone(), argument));
                        }
                    }
                }
                type_args
                    .iter()
                    .find_map(|argument| self.multi_slot_enum_payload(&argument.node, depth + 1))
            }
            TypeKind::Ref { inner } | TypeKind::MutRef { inner } => {
                self.multi_slot_enum_payload(&inner.node, depth + 1)
            }
            _ => None,
        }
    }

    fn mentions_unresolved_type_parameter(&self, ty: &TypeKind) -> bool {
        if self.is_unresolved_type_parameter(ty) {
            return true;
        }
        match ty {
            TypeKind::Named { type_args, .. } => type_args
                .iter()
                .any(|arg| self.mentions_unresolved_type_parameter(&arg.node)),
            TypeKind::Ref { inner }
            | TypeKind::MutRef { inner }
            | TypeKind::RawPtr { inner, .. }
            | TypeKind::FlexibleArray { elem_ty: inner }
            | TypeKind::Slice { elem_ty: inner }
            | TypeKind::Array { elem_ty: inner, .. } => {
                self.mentions_unresolved_type_parameter(&inner.node)
            }
            _ => false,
        }
    }

    /// A type parameter not yet substituted (a caller's own `U`): its bounds
    /// are checked where the caller is instantiated.
    fn is_unresolved_type_parameter(&self, ty: &TypeKind) -> bool {
        matches!(ty, TypeKind::Named { name, type_args }
            if type_args.is_empty()
                && !self.resolve_symbol(name).is_some_and(|symbol| symbol.kind == SymbolKind::TypeName))
    }

    /// The method signatures of a bound's trait, named plainly or through
    /// its module (`marks.Tag`).
    /// A bound's trait name and type arguments: `AsRef[String]` is
    /// (`AsRef`, [String]).
    fn bound_parts(&self, bound: &str) -> (String, Vec<TypeKind>) {
        let Some(open) = bound.find('[') else {
            return (bound.to_string(), Vec::new());
        };
        let tokens = crate::lexer::Lexer::new(bound).tokenize();
        let parsed = crate::parser::Parser::new(tokens).parse_type_text();
        let arguments = match parsed {
            Some(TypeKind::Named { type_args, .. }) => type_args.into_iter().map(|argument| argument.node).collect(),
            _ => Vec::new(),
        };
        (bound[..open].to_string(), arguments)
    }

    /// The method signatures of a bound's trait with the bound's type
    /// arguments substituted for the trait's parameters.
    fn bound_trait_signatures(
        &self,
        bound: &str,
    ) -> Option<HashMap<String, super::TraitMethodSignature>> {
        let (base, arguments) = self.bound_parts(bound);
        let methods = self
            .trait_method_signatures
            .get(&base)
            .or_else(|| self.trait_method_signatures.get(base.rsplit('.').next()?))?;
        if arguments.is_empty() {
            return Some(methods.clone());
        }
        let params = self
            .resolve_symbol(&base)
            .map(|symbol| symbol.generic_params.clone())
            .unwrap_or_default();
        let substitution: std::collections::HashMap<String, TypeKind> =
            params.into_iter().zip(arguments).collect();
        Some(
            methods
                .iter()
                .map(|(name, signature)| {
                    let mut signature = signature.clone();
                    signature.params = signature
                        .params
                        .iter()
                        .map(|param| substitute_type_kind(param, &substitution))
                        .collect();
                    signature.return_ty = substitute_type_kind(&signature.return_ty, &substitution);
                    (name.clone(), signature)
                })
                .collect(),
        )
    }

    /// Whether `argument` implements the instantiated generic bound
    /// `Trait[Args]`: some impl's target unifies with `argument` and its trait
    /// arguments, under that unification, equal the bound's.
    fn implements_generic_bound(&self, argument: &TypeKind, bound: &str) -> bool {
        let (base, bound_args) = self.bound_parts(bound);
        let base = base.rsplit('.').next().unwrap_or(&base).to_string();
        let type_name = super::declare::type_kind_base_name(argument);
        // The impl is found by the referenced type's name (`&K` with
        // `impl Conv[i64] for K`), so its target is matched against that
        // type too.
        let argument = without_references(argument);
        let rendered: Vec<String> = bound_args
            .iter()
            .map(|argument| self.resolve_type_aliases(argument).to_string())
            .collect();
        self.generic_trait_impls.iter().any(|(implemented, target, trait_ty)| {
            if *implemented != type_name {
                return false;
            }
            let TypeKind::Named { name, type_args } = trait_ty else {
                return false;
            };
            if name.rsplit('.').next() != Some(base.as_str()) || type_args.len() != rendered.len() {
                return false;
            }
            let mut substitution = std::collections::HashMap::new();
            infer_type_subst(&target.ty, argument, &target.binders, &mut substitution);
            // `impl Conv[i64] for P[A, fn(i64) i64]` does not cover
            // `P[i64, i64]` (C20fe review 2).
            let covered = self.resolve_type_aliases(&substitute_type_kind(&target.ty, &substitution));
            if !self.types_compatible(&covered, argument) {
                return false;
            }
            type_args.iter().zip(&rendered).all(|(implemented, wanted)| {
                let concrete = substitute_type_kind(&implemented.node, &substitution);
                self.resolve_type_aliases(&concrete).to_string() == *wanted
            })
        })
    }

    /// `bound` with the enclosing generic's parameters replaced by their
    /// concrete arguments (`AsRef[Array[T]]` with T = i64).
    pub(super) fn instantiate_bound(&self, bound: &str, substitution: &std::collections::HashMap<String, TypeKind>) -> String {
        let (base, arguments) = self.bound_parts(bound);
        if arguments.is_empty() {
            return bound.to_string();
        }
        let rendered: Vec<String> = arguments
            .iter()
            .map(|argument| substitute_type_kind(argument, substitution).to_string())
            .collect();
        format!("{base}[{}]", rendered.join(", "))
    }

    /// Whether values of `ty` are duplicated rather than moved (`Copy`).
    /// D-043 stage B2: the type of `object[i:j]` when `object` is a `[T]`
    /// slice or a local fixed array with `Copy` elements: `Array[T]`, built by
    /// the prelude `__slice_copy[T]` (requested here). `None` leaves the
    /// "cannot be sliced" diagnostic (`Copy` was checked by
    /// `check_array_slice_elements`).
    fn fixed_or_slice_view(&mut self, object: &Expr, object_ty: Option<&TypeKind>, span: Span) -> Option<TypeKind> {
        let (element, fixed) = match self.resolve_type_aliases(object_ty?) {
            TypeKind::Array { elem_ty, .. } => (elem_ty.node.clone(), true),
            TypeKind::Slice { elem_ty } => (elem_ty.node.clone(), false),
            // Through a reference the array's layout is unknown (packed in
            // a field or an `Array` element).
            _ => return None,
        };
        if !self.is_copy_type(&element) {
            return None;
        }
        if fixed {
            let borrowed = Spanned::new(
                ExprKind::Unary { op: UnaryOpKind::Ref, expr: Box::new(object.clone()) },
                object.span,
            );
            if !self.is_local_fixed_array_place(&borrowed) {
                self.push_error(
                    span,
                    "S04",
                    "only a local fixed-size array can be sliced; copy the elements into a local array or an `Array` first".to_string(),
                );
                return Some(TypeKind::Named { name: "Array".to_string(), type_args: vec![Spanned::new(element, span)] });
            }
        }
        let name = self.resolve_bare_fn_name("__slice_copy").unwrap_or_else(|| "__slice_copy".to_string());
        let symbol = self.resolve_symbol(&name)?.clone();
        let type_args = vec![element.clone()];
        // Its parameter is not always spelled `E` (plan C20kk).
        let parameter = symbol.generic_params.first()?.clone();
        let subst: HashMap<String, TypeKind> = HashMap::from([(parameter, element.clone())]);
        let params: Vec<TypeKind> = symbol.params.iter().map(|param| substitute_type_kind(param, &subst)).collect();
        let result = symbol.ty.as_ref().map(|ty| substitute_type_kind(ty, &subst))?;
        self.record_fn_value_layout(&name, &type_args, &params, Some(&result), false, span);
        let mono_name = mangle_monomorphized(&name, &type_args);
        if !self.has_monomorphization(&name, &type_args, &mono_name) {
            self.monomorphizations.push(MonomorphizationInfo {
                fn_name: name.clone(),
                type_args,
                mangled_name: mono_name.clone(),
            });
        }
        let from = self.current_function.last().cloned().unwrap_or_else(|| "__program__".to_string());
        self.add_dependency_edge(DependencyKind::Call, &from, &mono_name);
        Some(result)
    }

    /// Whether a method receiver (through references) may be text, a list or
    /// bytes, whose `len` is built in. The methods of a declared struct or
    /// enum come only from its `impl` blocks; a generic parameter may be
    /// anything.
    fn may_have_builtin_len(&self, ty: Option<&TypeKind>) -> bool {
        let Some(ty) = ty else { return true };
        let receiver = match self.resolve_type_aliases(ty) {
            TypeKind::Ref { inner } | TypeKind::MutRef { inner } => self.resolve_type_aliases(&inner.node),
            other => other,
        };
        match &receiver {
            TypeKind::Named { name, .. } => {
                !(self.struct_defs.contains_key(name) || self.enums.contains_key(name))
                    || self.current_generic_params.iter().any(|scope| scope.contains(name))
            }
            TypeKind::Bool | TypeKind::Void | TypeKind::Fn { .. } => false,
            other => !Self::is_integer(other) && !Self::is_float(other),
        }
    }

    /// The element type of a receiver `view` applies to (D-046): a fixed
    /// array or a `[T]` slice held directly, not through a reference.
    fn window_element(&self, object_ty: Option<&TypeKind>) -> Option<TypeKind> {
        match self.resolve_type_aliases(object_ty?) {
            TypeKind::Array { elem_ty, .. } | TypeKind::Slice { elem_ty } => Some(elem_ty.node),
            _ => None,
        }
    }

    /// `a.view(i, j)` (D-046): the elements `i..j` of a local fixed array or
    /// a `[T]` slice as a `[T]` slice of the same storage (bounds-checked at
    /// run time). A fixed array must be a local place: elsewhere its layout
    /// may be packed, unlike the register blocks a slice reads.
    fn fixed_or_slice_window(&mut self, object: &Expr, object_ty: Option<&TypeKind>, args: &[ExprEval], span: Span) -> Option<TypeKind> {
        let element = self.window_element(object_ty)?;
        let fixed = matches!(self.resolve_type_aliases(object_ty?), TypeKind::Array { .. });
        if args.len() != 2 {
            self.push_error(span, "S08", format!("view() takes 2 arguments (start, end), got {}", args.len()));
        } else if args.iter().any(|arg| arg.ty.as_ref().is_some_and(|ty| !Self::is_integer(&self.resolve_type_aliases(ty)))) {
            self.push_error(span, "S08", "view() bounds must be integers (`usize` element indices)".to_string());
        }
        if fixed {
            let borrowed = Spanned::new(
                ExprKind::Unary { op: UnaryOpKind::Ref, expr: Box::new(object.clone()) },
                object.span,
            );
            if !self.is_local_fixed_array_place(&borrowed) {
                self.push_error(
                    span,
                    "S04",
                    "only a local fixed-size array has a view; copy the elements into a local array first".to_string(),
                );
            }
        }
        Some(TypeKind::Slice { elem_ty: Box::new(Spanned::new(element, span)) })
    }

    /// `&a` or `&a[i]...` where `a` is a local variable or parameter that
    /// holds a fixed array itself (not a reference to one): its elements are
    /// register-slot blocks, the layout a `[T]` slice reads.
    fn is_local_fixed_array_place(&self, expr: &Expr) -> bool {
        let ExprKind::Unary { op: UnaryOpKind::Ref, expr: place } = &expr.node else {
            return false;
        };
        let mut place = place.as_ref();
        loop {
            match &place.node {
                ExprKind::Group(inner) => place = inner,
                ExprKind::Index { object, indices } if indices.len() == 1 => place = object,
                ExprKind::Ident(name) => {
                    return self
                        .scopes
                        .iter()
                        .skip(1)
                        .rev()
                        .find_map(|scope| scope.get(name))
                        .and_then(|symbol| symbol.ty.as_ref())
                        .is_some_and(|ty| matches!(self.resolve_type_aliases(ty), TypeKind::Array { .. }));
                }
                _ => return false,
            }
        }
    }

    /// D-043: `a[i:j]` of an array copies its elements, so they must be
    /// `Copy`; a step (`a[i:j:k]`) is not available for arrays.
    fn check_array_slice_elements(&mut self, object: Option<&TypeKind>, method: &str, span: Span) {
        if method != "__view" && method != "__slice" {
            return;
        }
        let Some(object) = object else { return };
        let container = match self.resolve_type_aliases(object) {
            TypeKind::Ref { inner } | TypeKind::MutRef { inner } => self.resolve_type_aliases(&inner.node),
            other => other,
        };
        let element = match &container {
            TypeKind::Named { name, type_args } if name == "Array" && type_args.len() == 1 => {
                type_args[0].node.clone()
            }
            TypeKind::Array { elem_ty, .. } | TypeKind::Slice { elem_ty } => elem_ty.node.clone(),
            _ => return,
        };
        if method == "__slice" {
            self.push_error(
                span,
                "S04",
                format!("`{container}` cannot be sliced with a step; copy the elements in a loop"),
            );
            return;
        }
        if !self.is_copy_type(&element) {
            self.push_error(
                span,
                "S10",
                format!(
                    "slicing `{container}` copies its elements, but `{element}` is not `Copy`; build the new array in a loop (moving or cloning each element)"
                ),
            );
        }
    }

    pub(super) fn is_copy_type(&self, ty: &TypeKind) -> bool {
        match self.resolve_type_aliases(ty) {
            // `void` holds nothing to move (plan C20ea).
            TypeKind::Void => true,
            TypeKind::Bool
            | TypeKind::Int8
            | TypeKind::Int16
            | TypeKind::Int32
            | TypeKind::Int64
            | TypeKind::Uint8
            | TypeKind::Uint16
            | TypeKind::Uint32
            | TypeKind::Uint64
            | TypeKind::Isize
            | TypeKind::Usize
            | TypeKind::Float16
            | TypeKind::Float32
            | TypeKind::Float64
            | TypeKind::Str
            | TypeKind::Bytes
            | TypeKind::RawPtr { .. }
            | TypeKind::CFn { .. }
            | TypeKind::Ref { .. } => true,
            // A `[T]` slice is a read-only view, copied like `str` (D-046).
            TypeKind::Slice { .. } => true,
            TypeKind::Named { name, type_args } if type_args.is_empty() => {
                // A generic parameter is Copy only under a `Copy` bound.
                if self.current_generic_params.iter().any(|scope| scope.contains(&name)) {
                    return self.current_generic_bounds().iter().any(|(param, bound)| {
                        *param == name && bound.rsplit('.').next() == Some("Copy")
                    });
                }
                self.trait_impls.get(&name).is_some_and(|traits| traits.contains("Copy"))
            }
            // `P[T]` with `impl Copy for P[T]` is Copy when its arguments are.
            TypeKind::Named { name, type_args } => {
                self.trait_impls.get(&name).is_some_and(|traits| traits.contains("Copy"))
                    && type_args.iter().all(|argument| self.is_copy_type(&argument.node))
            }
            // D-045: a fixed array of `Copy` elements (plain words, or
            // `@derive(Copy)` aggregates copied element by element).
            TypeKind::Array { elem_ty, .. } => {
                !matches!(self.resolve_type_aliases(&elem_ty.node), TypeKind::MutRef { .. })
                    && self.is_copy_type(&elem_ty.node)
            }
            _ => false,
        }
    }

    /// A fixed array whose elements are plain `Copy` words (numbers, `bool`,
    /// `str`, shared references, raw pointers, nested such arrays): a block
    /// copy duplicates it. Arrays of `Copy` structs or enums are not, since
    /// those values are storage shells.
    pub(super) fn is_plain_copy_array(&self, ty: &TypeKind) -> bool {
        match self.resolve_type_aliases(ty) {
            TypeKind::Array { elem_ty, .. } => match self.resolve_type_aliases(&elem_ty.node) {
                TypeKind::Array { .. } => self.is_plain_copy_array(&elem_ty.node),
                TypeKind::Named { .. } | TypeKind::MutRef { .. } => false,
                other => self.is_copy_type(&other),
            },
            _ => false,
        }
    }

    /// D-036: whether a value of `ty` may move to another thread (`spawn`
    /// closures and results, `Channel[T]`, `qo`). Inferred structurally:
    /// primitives, owned aggregates whose fields, payloads and type arguments
    /// are transferable, and functions (closures capture only checked
    /// values). Borrowed values (`&T`, `str`, slices), trait objects, raw
    /// pointers outside the library's owning abstractions and `@thread_local`
    /// types are not. A library (std/prelude) type with raw-pointer fields
    /// and a consuming method (`free`, `join`) owns what they reach
    /// (`String`, `Array`, `Box`, `Channel`, `Qoroutine`): its transfer
    /// contract makes it transferable when its type arguments are. A generic parameter is transferable only under
    /// a `Transfer` bound.
    pub(super) fn is_transferable_type(&self, ty: &TypeKind) -> bool {
        self.transferable(ty, false, &mut HashSet::new())
    }

    /// Whether `ty` is transferable apart from the borrows it holds (`&T`,
    /// `str`, slices, also inside fields, payloads and type arguments).
    /// A closure may capture such a value: its borrows are tracked like any
    /// holder's and checked where the closure crosses a thread (D-036).
    pub(super) fn is_transferable_apart_from_borrows(&self, ty: &TypeKind) -> bool {
        self.transferable(ty, true, &mut HashSet::new())
    }

    fn transferable(&self, ty: &TypeKind, borrows: bool, visiting: &mut HashSet<String>) -> bool {
        match self.resolve_type_aliases(ty) {
            TypeKind::Ref { .. } | TypeKind::MutRef { .. } | TypeKind::Str | TypeKind::Slice { .. } if borrows => true,
            TypeKind::Bool
            | TypeKind::Int8
            | TypeKind::Int16
            | TypeKind::Int32
            | TypeKind::Int64
            | TypeKind::Uint8
            | TypeKind::Uint16
            | TypeKind::Uint32
            | TypeKind::Uint64
            | TypeKind::Isize
            | TypeKind::Usize
            | TypeKind::Float16
            | TypeKind::Float32
            | TypeKind::Float64
            | TypeKind::Void
            | TypeKind::Never
            | TypeKind::Bytes
            | TypeKind::CFn { .. } => true,
            // A closure only captures transferable values (checked where
            // it is created); its result is checked where it runs.
            TypeKind::Fn { .. } => true,
            TypeKind::Array { elem_ty, .. } => self.transferable(&elem_ty.node, borrows, visiting),
            TypeKind::Named { name, type_args } => {
                if self.current_generic_params.iter().any(|scope| scope.contains(&name)) && type_args.is_empty() {
                    return self.current_generic_bounds().iter().any(|(param, bound)| {
                        *param == name && bound.rsplit('.').next() == Some("Transfer")
                    });
                }
                let leaf = name.rsplit('.').next().unwrap_or(&name).to_string();
                if self.thread_local_types.contains(&name) || self.thread_local_types.contains(&leaf) {
                    return false;
                }
                if !type_args.iter().all(|argument| self.transferable(&argument.node, borrows, visiting)) {
                    return false;
                }
                if !visiting.insert(name.clone()) {
                    return true;
                }
                let params = self.declared_type_parameters(&name).cloned().unwrap_or_default();
                let substitution: std::collections::HashMap<String, TypeKind> = params
                    .iter()
                    .cloned()
                    .zip(type_args.iter().map(|argument| argument.node.clone()))
                    .collect();
                let contents: Vec<TypeKind> = self
                    .struct_defs
                    .get(&name)
                    .map(|fields| fields.iter().map(|(_, ty)| ty.clone()).collect())
                    .or_else(|| self.enums.get(&name).map(|info| info.variant_fields.values().flatten().cloned().collect()))
                    .unwrap_or_default();
                // A library type that ends its own life through a consuming
                // method (`free`, `Qoroutine.join`) owns what its pointers
                // reach: that is its transfer contract.
                let prefix = format!("{name}.");
                let library_owner = self
                    .resolve_symbol(&name)
                    .is_some_and(|symbol| self.is_library_span(symbol.span))
                    && self.consuming_receiver_methods.iter().any(|method| method.starts_with(&prefix));
                let result = contents.iter().all(|field| {
                    let field = substitute_type_kind(field, &substitution);
                    match self.resolve_type_aliases(&field) {
                        // The library abstraction owns what its pointers (and
                        // `String`'s view of its own buffer) reach.
                        TypeKind::RawPtr { .. } => library_owner,
                        TypeKind::Str => library_owner || borrows,
                        other => self.transferable(&other, borrows, visiting),
                    }
                });
                visiting.remove(&name);
                result
            }
            _ => false,
        }
    }

    fn check_bound(&mut self, argument: &TypeKind, param: &str, bound: &str, owner: &str, span: Span) {
        let argument = self.resolve_type_aliases(argument);
        // An error placeholder (`HashSet[<error>]` of a rejected
        // `HashSet.new()`) stands for a reported error: it failed `K: Hash`
        // again at every use (C20fl review 3).
        if self.is_unresolved_type_parameter(&argument) || type_contains_error(&argument) {
            return;
        }
        let base_trait = bound.split('[').next().unwrap_or(bound);
        let base_trait = base_trait.rsplit('.').next().unwrap_or(base_trait);
        // A reference type argument stands in for its referent (the impl is
        // found by the referent's name) only where that is the same call:
        // every method borrows `self` (`&Self!` only from an exclusive
        // reference) and names `Self` nowhere else. A by-value `self` moved
        // out of the referent, `Eq.eq(other: &Self)` compared addresses, a
        // `&Self!` method mutated through a shared reference (plan C20es).
        // Codegen loads the extra levels of `&T` with `T = &W`. `Display`
        // loads them for formatting.
        // A raw pointer implements no trait: `x.get()` of `T = *W` called
        // `W.get` with the pointer (batch 4 review 2).
        if matches!(argument, TypeKind::RawPtr { .. }) && !matches!(base_trait, "Copy" | "Transfer") {
            self.push_error(
                span,
                "S04",
                format!("`{argument}` does not implement `{bound}`, required by `{param}` of `{owner}`: a raw pointer implements no trait; dereference it in an `unsafe` block and pass the value"),
            );
            return;
        }
        if matches!(argument, TypeKind::Ref { .. } | TypeKind::MutRef { .. })
            && !matches!(base_trait, "Display" | "Copy" | "Transfer")
            && let Some(reason) = self.reference_argument_mismatch(&argument, bound)
        {
            self.push_error(
                span,
                "S04",
                format!("`{argument}` does not implement `{bound}`, required by `{param}` of `{owner}`: a reference stands in for its referent only when every method borrows `self` and names `Self` nowhere else; {reason}"),
            );
            return;
        }
        if bound.contains('[') {
            if !self.implements_generic_bound(&argument, bound) {
                let type_name = super::declare::type_kind_base_name(&argument);
                self.push_error(
                    span,
                    "S04",
                    format!("`{type_name}` does not implement `{bound}`, required by `{param}` of `{owner}`"),
                );
            }
            return;
        }
        let trait_name = bound.rsplit('.').next().unwrap_or(bound);
        let type_name = super::declare::type_kind_base_name(&argument);
        if trait_name == "Transfer" {
            if !self.is_transferable_type(&argument) {
                self.push_error(
                    span,
                    "S10",
                    format!(
                        "`{argument}` cannot cross a thread boundary (`{param}` of `{owner}` must be `Transfer`): references, `str` views, trait objects, raw pointers and `@thread_local` types are not transferable"
                    ),
                );
            }
            return;
        }
        if trait_name == "Copy" {
            if !self.is_copy_type(&argument) {
                self.push_error(
                    span,
                    "S04",
                    format!("`{argument}` is not `Copy`, required by `{param}` of `{owner}`"),
                );
            }
            return;
        }
        if !self
            .trait_impls
            .get(&type_name)
            .is_some_and(|traits| traits.contains(trait_name) || traits.contains(bound))
        {
            self.push_error(
                span,
                "S04",
                format!("`{type_name}` does not implement `{bound}`, required by `{param}` of `{owner}`"),
            );
        } else if let Some(note) = self
            .impl_target_note(trait_name, &argument)
            .or_else(|| self.impl_target_note(bound, &argument))
        {
            self.push_error(
                span,
                "S04",
                format!("`{argument}` does not implement `{bound}` ({note}), required by `{param}` of `{owner}`"),
            );
        }
    }

    /// Bounds name declared traits, and a bounded type used anywhere (not
    /// only through its methods) satisfies them.
    pub(super) fn check_bounded_declarations_and_types(&mut self) {
        let mut declared: Vec<(String, Vec<(String, String)>)> = self
            .generic_bounds
            .iter()
            .map(|(owner, bounds)| (owner.clone(), bounds.clone()))
            .collect();
        declared.sort();
        for (owner, bounds) in &declared {
            let span = self
                .resolve_symbol(owner)
                .map(|symbol| symbol.span)
                .unwrap_or(Span::new(0, 0, 0, 0));
            for (param, bound) in bounds {
                let base = bound.split('[').next().unwrap_or(bound);
                let trait_name = base.rsplit('.').next().unwrap_or(base);
                // `Copy` is a compiler-known marker trait (В23А).
                if trait_name != "Copy"
                    && trait_name != "Transfer"
                    && !self.trait_method_slots.contains_key(trait_name)
                    && !self.trait_method_slots.contains_key(bound.as_str())
                    && self.bound_trait_signatures(bound).is_none()
                {
                    self.push_error(
                        span,
                        "S04",
                        format!("bound `{param}: {bound}` of `{owner}` does not name a trait"),
                    );
                }
            }
        }
        let mut seen = HashSet::new();
        let mut pending: Vec<(TypeKind, Span)> = self
            .annotated_exprs
            .iter()
            .filter_map(|annotation| annotation.ty.clone().map(|ty| (ty, annotation.span)))
            .collect();
        // Field types are checked where they are declared, even if the
        // struct is never used (`struct S { c: Channel[str] }`); a field
        // mentioning the struct's own parameters is checked per use.
        let mut structs: Vec<(&String, &Vec<(String, TypeKind)>)> = self.struct_defs.iter().collect();
        structs.sort_by(|left, right| left.0.cmp(right.0));
        for (name, fields) in structs {
            let Some(span) = self.resolve_symbol(name).map(|symbol| symbol.span) else {
                continue;
            };
            if self.is_library_span(span) {
                continue;
            }
            let params = self.declared_type_parameters(name).cloned().unwrap_or_default();
            for (_, field) in fields {
                if !type_mentions_params(field, &params) {
                    pending.push((field.clone(), span));
                }
            }
        }
        while let Some((ty, span)) = pending.pop() {
            match ty {
                TypeKind::Named { name, type_args } if !type_args.is_empty() => {
                    for arg in &type_args {
                        pending.push((arg.node.clone(), span));
                    }
                    let key = format!("{name}{type_args:?}");
                    if !seen.insert(key) {
                        continue;
                    }
                    let Some(bounds) = self.generic_bounds.get(&name).cloned() else {
                        continue;
                    };
                    let params = self.declared_type_parameters(&name).cloned().unwrap_or_default();
                    let substitution: std::collections::HashMap<String, TypeKind> = params
                        .iter()
                        .cloned()
                        .zip(type_args.iter().map(|argument| argument.node.clone()))
                        .collect();
                    let binders = self
                        .annotation_binders
                        .get(&(span.start, span.end))
                        .cloned()
                        .unwrap_or_default();
                    for (param, bound) in &bounds {
                        if let Some(index) = params.iter().position(|candidate| candidate == param)
                            && let Some(argument) = type_args.get(index)
                            && !type_mentions_params(&argument.node, &binders)
                        {
                            let bound = self.instantiate_bound(bound, &substitution);
                            self.check_bound(&argument.node, param, &bound, &name, span);
                        }
                    }
                }
                TypeKind::Ref { inner } | TypeKind::MutRef { inner } => {
                    pending.push((inner.node, span));
                }
                _ => {}
            }
        }
    }

    /// The trait's impl for `concrete`'s type name targets `concrete`'s type
    /// arguments too: `impl Run for W[i64]` gives no `dyn Run` for
    /// `W[String]`, whose vtable would call that impl, and `W[String]` does
    /// not satisfy `T: Run` (plan C20fe).
    fn impl_target_matches(&self, trait_name: &str, concrete: &TypeKind) -> bool {
        // A bound argument `&P[i64, i64]` finds the impl by the referenced
        // type's name, so the referenced type must be covered too.
        let concrete = without_references(concrete);
        let TypeKind::Named { type_args, .. } = concrete else {
            return true;
        };
        if type_args.is_empty() {
            return true;
        }
        let type_name = super::declare::type_kind_base_name(concrete);
        let Some(targets) = self.trait_impl_targets.get(&(type_name, trait_name.to_string())) else {
            return true;
        };
        targets.iter().any(|target| self.impl_target_covers(target, concrete))
    }

    /// Whether an impl declared for `target` (`W[T]`, `W[i64]`) covers
    /// `concrete`, binding only the impl's own binders.
    fn impl_target_covers(&self, target: &super::ImplTarget, concrete: &TypeKind) -> bool {
        let mut substitution = std::collections::HashMap::new();
        infer_type_subst(&target.ty, concrete, &target.binders, &mut substitution);
        let covered = self.resolve_type_aliases(&substitute_type_kind(&target.ty, &substitution));
        self.types_compatible(&covered, concrete)
    }

    /// Why the impls of `trait_name` for `concrete`'s type do not cover
    /// `concrete`'s type arguments; `None` when they do or when there is no
    /// such impl at all.
    pub(super) fn impl_target_note(&self, trait_name: &str, concrete: &TypeKind) -> Option<String> {
        if self.impl_target_matches(trait_name, concrete) {
            return None;
        }
        let type_name = super::declare::type_kind_base_name(concrete);
        let targets = self.trait_impl_targets.get(&(type_name.clone(), trait_name.to_string()))?;
        let short = trait_name.rsplit('.').next().unwrap_or(trait_name);
        if targets
            .iter()
            .all(|target| matches!(&target.ty, TypeKind::Named { type_args, .. } if type_args.is_empty()))
        {
            return Some(format!(
                "its `{type_name}` impl of `{short}` names no type arguments; write `impl {short} for {type_name}[..]`"
            ));
        }
        let shown: Vec<String> = targets.iter().map(|target| format!("`{}`", target.ty)).collect();
        Some(format!(
            "its `{type_name}` impl of `{short}` targets other type arguments: {}",
            shown.join(", ")
        ))
    }

    /// A note for a rejected conversion of `actual` to `expected` when a
    /// trait object in `expected` (`dyn Run`, `&dyn Run`, `Box[dyn Run]`)
    /// meets a type that implements the trait only for other type
    /// arguments; empty otherwise.
    pub(super) fn dyn_impl_target_note(&self, expected: &TypeKind, actual: &TypeKind) -> String {
        fn find(analyzer: &Analyzer, expected: &TypeKind, actual: &TypeKind) -> Option<String> {
            match (expected, actual) {
                (TypeKind::Dyn { trait_name }, TypeKind::Named { .. }) => analyzer.impl_target_note(trait_name, actual),
                (
                    TypeKind::Ref { inner: expected } | TypeKind::MutRef { inner: expected },
                    TypeKind::Ref { inner: actual } | TypeKind::MutRef { inner: actual },
                ) => find(analyzer, &expected.node, &actual.node),
                (TypeKind::Array { elem_ty: expected, .. }, TypeKind::Array { elem_ty: actual, .. })
                | (TypeKind::Slice { elem_ty: expected }, TypeKind::Slice { elem_ty: actual }) => {
                    find(analyzer, &expected.node, &actual.node)
                }
                (TypeKind::Named { type_args: expected, .. }, TypeKind::Named { type_args: actual, .. }) => expected
                    .iter()
                    .zip(actual)
                    .find_map(|(expected, actual)| find(analyzer, &expected.node, &actual.node)),
                _ => None,
            }
        }
        find(self, &self.resolve_type_aliases(expected), &self.resolve_type_aliases(actual))
            .map(|note| format!(" ({note})"))
            .unwrap_or_default()
    }

    /// A generic value coerced to `dyn Trait` dispatches to its specialized
    /// methods (`Holder.hash_code<P>`): request them and keep them reachable.
    /// A trait object of `concrete` is built here: its vtable references
    /// every trait method of `concrete`, so they are reachable.
    fn request_dyn_vtable_methods(&mut self, trait_name: &str, concrete: &TypeKind) {
        let TypeKind::Named { name, type_args } = concrete else {
            return;
        };
        // A generic parameter: each specialization requests its own type
        // (see `close_monomorphization_dependencies`).
        if self.current_generic_params.iter().any(|params| params.contains(name)) {
            if let Some(function) = self.current_function.last().cloned() {
                self.generic_dyn_vtables
                    .entry(function)
                    .or_default()
                    .insert((name.clone(), trait_name.to_string()));
            }
            return;
        }
        if !type_args.is_empty() {
            let declared = TypeKind::Dyn { trait_name: trait_name.to_string() };
            return self.request_dyn_vtable_specializations(&declared, concrete);
        }
        let from = self
            .current_function
            .last()
            .cloned()
            .unwrap_or_else(|| "__program__".to_string());
        for method in self.trait_method_slots.get(trait_name).cloned().unwrap_or_default() {
            let fn_name = format!("{name}.{method}");
            self.resolve_for_read(&fn_name);
            self.add_dependency_edge(DependencyKind::Call, &from, &fn_name);
        }
    }

    fn request_dyn_vtable_specializations(&mut self, declared: &TypeKind, value: &TypeKind) {
        let TypeKind::Dyn { trait_name } = self.resolve_type_aliases(declared) else {
            return;
        };
        let TypeKind::Named { name, type_args } = self.resolve_type_aliases(value) else {
            return;
        };
        if type_args.is_empty() {
            return;
        }
        let type_args: Vec<TypeKind> = type_args.into_iter().map(|arg| arg.node).collect();
        let methods = self.trait_method_slots.get(&trait_name).cloned().unwrap_or_default();
        let from = self
            .current_function
            .last()
            .cloned()
            .unwrap_or_else(|| "__program__".to_string());
        for method in methods {
            let fn_name = format!("{name}.{method}");
            let mangled = mangle_monomorphized(&fn_name, &type_args);
            if !self.monomorphizations.iter().any(|mono| mono.mangled_name == mangled) {
                let params = self.generic_params_for_function(&fn_name);
                self.record_specialization_layout(&fn_name, &params, &type_args);
                self.monomorphizations.push(MonomorphizationInfo {
                    fn_name: fn_name.clone(),
                    type_args: type_args.clone(),
                    mangled_name: mangled.clone(),
                });
            }
            self.resolve_for_read(&fn_name);
            self.add_dependency_edge(DependencyKind::Call, &from, &mangled);
        }
    }

    /// `E.B` naming a unit variant of a generic user enum: its type is the
    /// expected `E[..]`; without one it is S14 (plan C20fs: untyped, `bad(Mb.Non)`
    /// of `bad(x: i64)` passed the enum's address as the number).
    fn generic_unit_variant_type(&mut self, object: &Expr, variant: &str, span: Span) -> Option<TypeKind> {
        let ExprKind::Ident(enum_name) = &object.node else {
            return None;
        };
        let symbol = self.resolve_symbol(enum_name)?;
        if !matches!(symbol.kind, SymbolKind::TypeName) {
            return None;
        }
        let canonical = self
            .type_name_bindings
            .get(enum_name)
            .map(|binding| binding.name.clone())
            .unwrap_or_else(|| enum_name.clone());
        let params = self.declared_type_parameters(&canonical).cloned().unwrap_or_default();
        if params.is_empty() || self.enums.get(&canonical)?.variants.get(variant) != Some(&0) {
            return None;
        }
        if let Some(TypeKind::Named { name, type_args }) = self
            .contextual_expected_types
            .nearest_if_alone()
            .map(|expected| self.resolve_type_aliases(expected))
            && name == canonical
            && type_args.len() == params.len()
        {
            return Some(TypeKind::Named { name, type_args });
        }
        if canonical == "Option" {
            // Match unqualified `None`: `Option[<error>]` rejects `bad(Option.None)`
            // as S08 while letting surrounding `Option[T]` contexts supply `T`
            // and unconstrained uses hit end-of-analysis S14 (plan C20fs).
            return Some(TypeKind::Named {
                name: canonical,
                type_args: vec![Spanned::new(TypeKind::Error, span)],
            });
        }
        self.push_error(
            span,
            "S14",
            format!(
                "cannot infer type argument `{}` of `{enum_name}.{variant}`; declare the value's type (`const v: {enum_name}[..] = {enum_name}.{variant}`)",
                params.join("`, `")
            ),
        );
        Some(TypeKind::Error)
    }

    /// Whether `E.B` names a unit variant of an enum (generic or not): a
    /// constructor, not a field place.
    pub(super) fn is_unit_variant_constructor(&self, object: &Expr, variant: &str) -> bool {
        let ExprKind::Ident(enum_name) = &object.node else {
            return false;
        };
        if !self
            .resolve_symbol(enum_name)
            .is_some_and(|symbol| matches!(symbol.kind, SymbolKind::TypeName))
        {
            return false;
        }
        let canonical = self
            .type_name_bindings
            .get(enum_name)
            .map(|binding| binding.name.clone())
            .unwrap_or_else(|| enum_name.clone());
        self.enums
            .get(&canonical)
            .is_some_and(|info| info.variants.get(variant) == Some(&0))
    }

    pub(super) fn unit_variant_type(&self, object: &Expr, variant: &str) -> Option<TypeKind> {
        let ExprKind::Ident(enum_name) = &object.node else {
            return None;
        };
        let symbol = self.resolve_symbol(enum_name)?;
        if !matches!(symbol.kind, SymbolKind::TypeName) || !symbol.generic_params.is_empty() {
            return None;
        }
        let canonical = self
            .type_name_bindings
            .get(enum_name)
            .map(|binding| binding.name.clone())
            .unwrap_or_else(|| enum_name.clone());
        if self
            .struct_generic_params
            .get(&canonical)
            .is_some_and(|params| !params.is_empty())
        {
            return None;
        }
        let info = self.enums.get(&canonical)?;
        (info.variants.get(variant) == Some(&0)).then(|| TypeKind::Named {
            name: canonical,
            type_args: Vec::new(),
        })
    }

    /// Types an integer literal expression (`2`, `-3`, `(1 + 2)`) taken as a
    /// float, also as the arms of a `match`/`if` value, as that float
    /// (plan C20fq).
    /// Defers each integer literal value of `expr` (through groups and
    /// `if`/`match` arms) taken as the bare type parameter `expected` to the
    /// specializations, where only an integer `T` is that integer (plan
    /// C20gf: `[x, 1]` of `x: T` with `T = f64` held integer bits).
    fn is_bare_type_parameter(&self, ty: &TypeKind) -> bool {
        matches!(self.resolve_type_aliases(ty), TypeKind::Named { name, type_args }
            if type_args.is_empty() && self.current_generic_params.iter().any(|params| params.contains(&name)))
    }

    fn defer_integer_literals_for_type_parameter(&mut self, expr: &Expr, expected: &TypeKind) {
        let (name, type_args) = match self.resolve_type_aliases(expected) {
            TypeKind::Named { name, type_args } => (name, type_args),
            // Each element of `[1, 2]` for `[T; 2]`: `T = str` read the
            // integer as a text's address (plan C20ix).
            TypeKind::Array { elem_ty, .. } => {
                match &strip_expr_groups(expr).node {
                    ExprKind::ArrayLit(elems) => {
                        for elem in elems {
                            self.defer_integer_literals_for_type_parameter(elem, &elem_ty.node);
                        }
                    }
                    ExprKind::Match { arms, .. } => {
                        for arm in arms {
                            self.defer_integer_literals_for_type_parameter(&arm.expr, expected);
                        }
                    }
                    _ => {}
                }
                return;
            }
            _ => return,
        };
        if !type_args.is_empty() || !self.current_generic_params.iter().any(|params| params.contains(&name)) {
            return;
        }
        self.defer_integer_literals_as(expr, &name);
    }

    fn defer_integer_literals_as(&mut self, expr: &Expr, parameter: &str) {
        match &expr.node {
            ExprKind::Group(inner) => self.defer_integer_literals_as(inner, parameter),
            ExprKind::Match { arms, .. } => {
                for arm in arms {
                    self.defer_integer_literals_as(&arm.expr, parameter);
                }
            }
            _ => {
                if let Some(value) = crate::evaluation::integer_literal_value(expr) {
                    self.defer_integer_literal(expr.span, parameter, value);
                }
            }
        }
    }

    fn retype_float_literals(&mut self, expr: &Expr, float_ty: &TypeKind) {
        self.forget_wide_constants(expr.span);
        match &expr.node {
            ExprKind::Match { arms, .. } => {
                for arm in arms {
                    self.retype_float_literals(&arm.expr, float_ty);
                }
                // A value of literal arms only (`if b { 1 } else { 2 }` as
                // an arm or operand of a float) is that float as well.
                if let Some(annotation) =
                    self.annotated_exprs.iter_mut().rev().find(|annotation| annotation.span == expr.span)
                    && annotation.ty.as_ref().is_some_and(Self::is_integer)
                {
                    annotation.ty = Some(float_ty.clone());
                }
                return;
            }
            // `(2)`, `(1 + 2)` and `(if c { 1 } else { 4 })` retype the
            // expression inside and the group itself: an operator reads its
            // operand's own span (C20fq review: `(if c { 1 } else { 4 }) *
            // 0.25` multiplied integers).
            ExprKind::Group(inner) => {
                self.retype_float_literals(inner, float_ty);
                let value = crate::evaluation::integer_literal_value(expr);
                if let Some(annotation) =
                    self.annotated_exprs.iter_mut().rev().find(|annotation| annotation.span == expr.span)
                    && annotation.ty.as_ref().is_some_and(Self::is_integer)
                {
                    annotation.ty = Some(float_ty.clone());
                    annotation.const_value = value.map(|value| ConstValue::Float(value as f64));
                }
                return;
            }
            _ => {}
        }
        let Some(value) = crate::evaluation::integer_literal_value(expr) else {
            return;
        };
        if let Some(annotation) = self
            .annotated_exprs
            .iter_mut()
            .rev()
            .find(|annotation| annotation.span == expr.span)
        {
            annotation.ty = Some(float_ty.clone());
            annotation.const_value = Some(ConstValue::Float(value as f64));
        }
    }

    /// The constant an integer literal expression holds in a float slot:
    /// `const a: f64 = 3` folds `a - 1` as the float 2.0, not the integer 2
    /// (C20fq). The literal's exact value is used, so `18446744073709551615`
    /// is not read back from its wrapped `i64` constant.
    fn float_slot_constant(&self, value: ConstValue, expr: &Expr, slot: &TypeKind) -> ConstValue {
        match value {
            ConstValue::Int(raw) if Self::is_float(&self.resolve_type_aliases(slot)) => ConstValue::Float(
                crate::evaluation::integer_literal_value(expr).map_or(raw as f64, |exact| exact as f64),
            ),
            other => other,
        }
    }

    /// An integer literal expression, or a `match`/`if` value whose every
    /// arm is one or diverges (`if b { 1 } else { 2 }`): it takes the float
    /// a float arm or operand beside it needs (C20fq). An integer value does
    /// not.
    fn is_integer_literal_value(&self, expr: &Expr) -> bool {
        match &expr.node {
            _ if crate::evaluation::integer_literal_value(expr).is_some() => true,
            ExprKind::Group(inner) => self.is_integer_literal_value(inner),
            ExprKind::Match { arms, .. } => arms.iter().all(|arm| {
                self.is_integer_literal_value(&arm.expr)
                    || self
                        .latest_annotation(arm.expr.span)
                        .and_then(|annotation| annotation.ty.as_ref())
                        .is_some_and(|ty| matches!(self.resolve_type_aliases(ty), TypeKind::Never))
            }),
            _ => false,
        }
    }

    /// The float type of an arithmetic or comparison operand: `f64`, an
    /// alias of it, or a reference to one, which the operation loads
    /// (`mark_binary_autoderef`).
    fn float_operand_type(&self, ty: Option<&TypeKind>) -> Option<TypeKind> {
        let ty = match self.resolve_type_aliases(ty?) {
            TypeKind::Ref { inner } | TypeKind::MutRef { inner } => self.resolve_type_aliases(&inner.node),
            other => other,
        };
        Self::is_float(&ty).then_some(ty)
    }

    /// Whether an operand is an integer (or a reference to one) that its
    /// float peer would read as float bits.
    fn integer_operand(&self, ty: Option<&TypeKind>) -> bool {
        ty.map(|ty| match self.resolve_type_aliases(ty) {
            TypeKind::Ref { inner } | TypeKind::MutRef { inner } => self.resolve_type_aliases(&inner.node),
            other => other,
        })
        .is_some_and(|ty| Self::is_integer(&ty))
    }

    /// An integer operand beside a float one (`1.5 + 2`, `2 * x`, `x < 2`,
    /// `r * 2` of `r: &f64`, `z += 2`): an integer literal expression is that
    /// float, so it is retyped and its evaluation becomes the float's (the
    /// constant fold then sees 2.0). Returns the float type when the operand
    /// is an integer value instead: it is not a float (S01, C20fq), and an
    /// implicit conversion would read its bits as one.
    fn integer_operand_as_float(
        &mut self,
        operand: &Expr,
        eval: &mut ExprEval,
        peer: Option<&TypeKind>,
    ) -> Result<(), TypeKind> {
        let Some(float_ty) = self.float_operand_type(peer) else {
            return Ok(());
        };
        if !self.integer_operand(eval.ty.as_ref()) {
            return Ok(());
        }
        if !self.is_integer_literal_value(operand) {
            return Err(float_ty);
        }
        self.retype_float_literals(operand, &float_ty);
        eval.ty = Some(float_ty);
        eval.const_value =
            crate::evaluation::integer_literal_value(operand).map(|value| ConstValue::Float(value as f64));
        Ok(())
    }

    /// Whether two array types have the same length at every nesting level
    /// (`[[i64; 3]; 1]` and `[[i32; 1]; 1]` do not), whatever their elements.
    fn array_lengths_match(&self, expected: &TypeKind, actual: &TypeKind) -> bool {
        match (self.resolve_type_aliases(expected), self.resolve_type_aliases(actual)) {
            (
                TypeKind::Array { elem_ty: expected_elem, len: expected_len },
                TypeKind::Array { elem_ty: actual_elem, len: actual_len },
            ) => expected_len == actual_len && self.array_lengths_match(&expected_elem.node, &actual_elem.node),
            // An element type that is already an error is reported once.
            (TypeKind::Error, _) | (_, TypeKind::Error) => true,
            (TypeKind::Array { .. }, _) | (_, TypeKind::Array { .. }) => false,
            _ => true,
        }
    }

    /// An integer literal (or literal-only expression) must fit the integer
    /// type it initializes: `var y: u8 = 300;` is an error, not a wrap.
    /// `if c { 29 } else { 28 }` and similar: every branch is a literal that
    /// the expected type can hold, so no conversion is implied.
    fn literal_branches_fit(&self, expr: &Expr, expected: &TypeKind) -> bool {
        let fits = |branch: &Expr| {
            if let Some(value) = crate::evaluation::integer_literal_value(branch) {
                Self::integer_range(expected).is_some_and(|(min, max)| (min..=max).contains(&value))
                    || Self::is_float(expected)
            } else {
                Self::is_float(expected) && crate::evaluation::is_float_literal_expression(branch)
            }
        };
        let typed_as_expected = |branch: &Expr| {
            self.latest_annotation(branch.span)
                .and_then(|annotation| annotation.ty.as_ref())
                .is_some_and(|ty| {
                    std::mem::discriminant(&self.resolve_type_aliases(ty))
                        == std::mem::discriminant(expected)
                })
        };
        match &expr.node {
            ExprKind::Group(inner) => self.literal_branches_fit(inner, expected),
            ExprKind::Match { arms, .. } => arms.iter().all(|arm| {
                fits(&arm.expr)
                    || typed_as_expected(&arm.expr)
                    || matches!(arm.expr.node, ExprKind::Call { .. } | ExprKind::MethodCall { .. })
                        && self
                            .latest_annotation(arm.expr.span)
                            .is_some_and(|annotation| matches!(annotation.ty, Some(TypeKind::Never)))
                    || self.literal_branches_fit(&arm.expr, expected)
            }),
            _ => false,
        }
    }

    /// Every value of integer type `from` is a value of `to` (`i32` -> `i64`,
    /// `u8` -> `u32`, `u32` -> `i64`): the canonical slot needs no change.
    pub(super) fn integer_widens(from: &TypeKind, to: &TypeKind) -> bool {
        match (Self::integer_range(from), Self::integer_range(to)) {
            (Some((from_min, from_max)), Some((to_min, to_max))) => {
                to_min <= from_min && from_max <= to_max
            }
            _ => false,
        }
    }

    /// Two integer types that are both signed or both unsigned: an operator
    /// takes no other pair (`check_binary_signedness`).
    pub(super) fn integers_share_signedness(left: &TypeKind, right: &TypeKind) -> bool {
        match (Self::integer_range(left), Self::integer_range(right)) {
            (Some((left_min, _)), Some((right_min, _))) => (left_min == 0) == (right_min == 0),
            _ => false,
        }
    }

    /// Whether `ty` is an integer type of more bits than `than`, with the
    /// same signedness: the type of their sum (D-051).
    pub(super) fn is_wider_integer(ty: &TypeKind, than: &TypeKind) -> bool {
        Self::integers_share_signedness(ty, than) && Self::integer_widens(than, ty) && !Self::integer_widens(ty, than)
    }

    pub(super) fn is_unsigned_integer(ty: &TypeKind) -> bool {
        Self::integer_range(ty).is_some_and(|(min, _)| min == 0)
    }

    /// The width of an integer type.
    fn integer_bits(ty: &TypeKind) -> Option<u32> {
        let (min, max) = Self::integer_range(ty)?;
        Some(i128::BITS - max.leading_zeros() + u32::from(min < 0))
    }

    pub(super) fn integer_range(ty: &TypeKind) -> Option<(i128, i128)> {
        Some(match ty {
            TypeKind::Int8 => (i8::MIN.into(), i8::MAX.into()),
            TypeKind::Int16 => (i16::MIN.into(), i16::MAX.into()),
            TypeKind::Int32 => (i32::MIN.into(), i32::MAX.into()),
            TypeKind::Int64 | TypeKind::Isize => (i64::MIN.into(), i64::MAX.into()),
            TypeKind::Uint8 => (0, u8::MAX.into()),
            TypeKind::Uint16 => (0, u16::MAX.into()),
            TypeKind::Uint32 => (0, u32::MAX.into()),
            TypeKind::Uint64 | TypeKind::Usize => (0, u64::MAX.into()),
            _ => return None,
        })
    }

    /// The exact value of a folded constant of integer type `ty`.
    fn exact_integer_constant(value: &ConstValue, ty: &TypeKind) -> Option<i128> {
        let ConstValue::Int(raw) = value else {
            return None;
        };
        let unsigned = matches!(
            ty,
            TypeKind::Uint8 | TypeKind::Uint16 | TypeKind::Uint32 | TypeKind::Uint64 | TypeKind::Usize
        );
        Some(if unsigned { i128::from(*raw as u64) } else { i128::from(*raw) })
    }

    /// Constant `+ - *` (and unary minus, `MIN / -1`) of a typed operand must
    /// not overflow: the same operation panics at run time (checked integer
    /// arithmetic), so a constant one is a compile error.
    fn check_constant_overflow(
        &mut self,
        span: Span,
        op: &str,
        exact: Option<i128>,
        ty: Option<&TypeKind>,
    ) {
        let Some(ty) = ty.map(|ty| self.resolve_type_aliases(ty)) else {
            return;
        };
        let (Some(exact), Some((min, max))) = (exact, Self::integer_range(&ty)) else {
            return;
        };
        if exact < min || exact > max {
            self.push_error(
                span,
                "S06",
                format!(
                    "this arithmetic operation will overflow: {op} gives {}, outside `{ty}` ({min}..={max})",
                    // The product of two `u64` may not fit an `i128`.
                    if exact == i128::MAX { "a larger value".to_string() } else { exact.to_string() }
                ),
            );
        }
    }

    /// The integer literals that `expr` may yield: itself, or every arm of an
    /// `if` or `match`. False when it may yield anything else.
    fn integer_literal_parts<'e>(expr: &'e Expr, parts: &mut Vec<(&'e Expr, i128)>) -> bool {
        match &expr.node {
            ExprKind::Group(inner) if matches!(strip_expr_groups(inner).node, ExprKind::Match { .. }) => {
                Self::integer_literal_parts(inner, parts)
            }
            ExprKind::Match { arms, .. } => arms.iter().all(|arm| Self::integer_literal_parts(&arm.expr, parts)),
            _ => match crate::evaluation::literal_operand_value(expr) {
                Some(value) => {
                    parts.push((expr, value));
                    true
                }
                None => false,
            },
        }
    }

    /// The constants within `span` are operands of a constant with a value of
    /// its own, or take another type there.
    fn forget_wide_constants(&mut self, span: Span) {
        self.wide_constants
            .retain(|(constant, _)| !(span.start <= constant.start && constant.end <= span.end));
    }

    /// Report the constants whose value no integer type holds.
    pub(super) fn reject_wide_constants(&mut self) {
        for (span, value) in std::mem::take(&mut self.wide_constants) {
            let reported = self
                .errors
                .iter()
                .any(|error| error.code == "S06" && error.span.start <= span.end && span.start <= error.span.end);
            if !reported {
                let value = value.map(|value| format!(" {value}")).unwrap_or_default();
                self.push_error(
                    span,
                    "S06",
                    format!("integer constant{value} does not fit in any integer type; use a value in range"),
                );
            }
        }
    }

    /// The type of an integer literal that nothing else types: `i32`, or the
    /// `i64` or `u64` that its value needs (`5000000000`, plan C20ke).
    pub(super) fn literal_integer_type(value: i128) -> Option<TypeKind> {
        [TypeKind::Int32, TypeKind::Int64, TypeKind::Uint64]
            .into_iter()
            .find(|ty| Self::integer_range(ty).is_some_and(|(min, max)| (min..=max).contains(&value)))
    }

    /// The integer type under every array level of `ty`.
    fn innermost_integer(&self, ty: &TypeKind) -> Option<TypeKind> {
        let mut innermost = self.resolve_type_aliases(ty);
        while let TypeKind::Array { elem_ty, .. } = innermost {
            innermost = self.resolve_type_aliases(&elem_ty.node);
        }
        Self::is_integer(&innermost).then_some(innermost)
    }

    fn innermost_is_integer(&self, ty: &TypeKind) -> bool {
        self.innermost_integer(ty).is_some()
    }

    /// Whether two integers, or two arrays of integers, have different
    /// integer types: `types_compatible` takes any integer for any other.
    fn integers_differ(&self, left: &TypeKind, right: &TypeKind) -> bool {
        match (self.innermost_integer(left), self.innermost_integer(right)) {
            (Some(left), Some(right)) => std::mem::discriminant(&left) != std::mem::discriminant(&right),
            _ => false,
        }
    }

    /// The integer type of two arms or elements of different integer types,
    /// each with where it comes from: a literal takes the type of the other,
    /// and of two values one type must hold the other's (`u32` of `[a, w]`
    /// with `a: u8`, `w: u32`, plan C20kb). None when neither does, or when
    /// both types are the same.
    pub(super) fn joined_integer_type(
        &self,
        left: (&TypeKind, IntegerSource),
        right: (&TypeKind, IntegerSource),
    ) -> Option<TypeKind> {
        let (left_ty, right_ty) = (self.resolve_type_aliases(left.0), self.resolve_type_aliases(right.0));
        if !self.integers_differ(&left_ty, &right_ty) || !self.array_lengths_match(&left_ty, &right_ty) {
            return None;
        }
        let (left_integer, right_integer) = (self.innermost_integer(&left_ty)?, self.innermost_integer(&right_ty)?);
        let untyped = (left.1 != IntegerSource::Value, right.1 != IntegerSource::Value);
        // The elements of an array value do not convert.
        let converts = Self::is_integer(&left_ty) || (untyped.0 && untyped.1);
        match untyped {
            (true, false) if left.1 == IntegerSource::Computed && Self::extends_integer(&left_integer, &right_integer) => {
                Some(left.0.clone())
            }
            (false, true) if right.1 == IntegerSource::Computed && Self::extends_integer(&right_integer, &left_integer) => {
                Some(right.0.clone())
            }
            (true, false) => Some(right.0.clone()),
            (false, true) => Some(left.0.clone()),
            _ if converts && Self::integer_widens(&left_integer, &right_integer) => Some(right.0.clone()),
            _ if converts && Self::integer_widens(&right_integer, &left_integer) => Some(left.0.clone()),
            // `[1, 18446744073709551615]`: only the `u64` may hold both.
            (true, true) if matches!(left_integer, TypeKind::Uint64) => Some(left.0.clone()),
            (true, true) => Some(right.0.clone()),
            _ => None,
        }
    }

    /// Whether `ty` holds every value of `narrow`, which has fewer bits and
    /// the same signedness.
    fn extends_integer(ty: &TypeKind, narrow: &TypeKind) -> bool {
        Self::is_unsigned_integer(ty) == Self::is_unsigned_integer(narrow)
            && Self::integer_widens(narrow, ty)
            && !Self::integer_widens(ty, narrow)
    }

    fn integer_source(&self, expr: &Expr) -> IntegerSource {
        if !self.is_untyped_integer(expr) {
            IntegerSource::Value
        } else if computes_an_integer(expr) {
            IntegerSource::Computed
        } else {
            IntegerSource::Literal
        }
    }

    /// Whether the integer `expr` still takes the type its place needs: a
    /// literal, `1 << n`, an operation on such integers alone (`(1 << n) -
    /// 1`), an `if` or `match` of them, or an array literal of them. A shift
    /// that its context already gave a type is a value of that type.
    fn is_untyped_integer(&self, expr: &Expr) -> bool {
        if crate::evaluation::literal_operand_value(expr).is_some() {
            return true;
        }
        match &expr.node {
            ExprKind::Group(inner) => self.is_untyped_integer(inner),
            ExprKind::Unary { op: UnaryOpKind::Neg | UnaryOpKind::Not, expr: inner } => self.is_untyped_integer(inner),
            ExprKind::Match { arms, .. } => {
                arms.iter().any(|arm| self.is_untyped_integer(&arm.expr))
                    && arms.iter().all(|arm| self.expr_diverges(&arm.expr) || self.is_untyped_integer(&arm.expr))
            }
            ExprKind::ArrayLit(elems) => !elems.is_empty() && elems.iter().all(|elem| self.is_untyped_integer(elem)),
            ExprKind::Binary { left, op: BinOpKind::Shl | BinOpKind::Shr, .. } => {
                self.is_untyped_integer(left) && self.has_literal_type(expr, left)
            }
            ExprKind::Binary { left, op, right } => {
                matches!(
                    op,
                    BinOpKind::Add
                        | BinOpKind::Sub
                        | BinOpKind::Mul
                        | BinOpKind::Div
                        | BinOpKind::Mod
                        | BinOpKind::BitAnd
                        | BinOpKind::BitOr
                        | BinOpKind::BitXor
                ) && self.is_untyped_integer(left)
                    && self.is_untyped_integer(right)
            }
            _ => false,
        }
    }

    /// Whether the shift `shift` of the untyped integer `shifted` has the
    /// type that its literal has for want of another.
    fn has_literal_type(&self, shift: &Expr, shifted: &Expr) -> bool {
        if self.untyped_shifts.contains(&(shift.span.start, shift.span.end)) {
            return true;
        }
        let own = crate::evaluation::literal_operand_value(shifted)
            .and_then(Self::literal_integer_type)
            .or_else(|| self.annotated_type_at(shifted.span));
        match (self.annotated_type_at(shift.span), own) {
            (Some(shift), Some(own)) => std::mem::discriminant(&shift) == std::mem::discriminant(&own),
            _ => false,
        }
    }

    /// Give the untyped integer `expr` (`is_untyped_integer`) the integer
    /// type or type parameter `ty`, or an array of one: the operations in it
    /// compute in that type and its literals must fit it. `x + (1 << n)` of
    /// an `i64` shifted an `i32`, and `(if c { 100 } else { 50 }) + x` of a
    /// `u8` was checked as one (batch 20 review). Returns its constant.
    fn type_untyped_integer(&mut self, expr: &Expr, ty: &TypeKind) -> Option<ConstValue> {
        let resolved = self.resolve_type_aliases(ty);
        if self.innermost_integer(&resolved).is_none() && !self.is_bare_type_parameter(&resolved) {
            return None;
        }
        if !self.is_untyped_integer(expr) {
            return None;
        }
        let value = self.type_integer_parts(expr, &resolved);
        self.note_untyped_shifts(expr, false);
        value
    }

    /// `type_untyped_integer` for a type that only literals beside `expr`
    /// gave it: a value beside them all still decides
    /// (`w & ((1 << n) | 0xFFFF0000)` of a `u32`).
    fn type_literals_together(&mut self, expr: &Expr, ty: &TypeKind) -> Option<ConstValue> {
        let untyped = self.is_untyped_integer(expr);
        let value = self.type_untyped_integer(expr, ty);
        if untyped {
            self.note_untyped_shifts(expr, true);
        }
        value
    }

    /// Whether the shifts in the untyped integer `expr` still take a type.
    fn note_untyped_shifts(&mut self, expr: &Expr, untyped: bool) {
        match &expr.node {
            ExprKind::Group(inner) | ExprKind::Unary { expr: inner, .. } => self.note_untyped_shifts(inner, untyped),
            ExprKind::Match { arms, .. } => {
                for arm in arms {
                    self.note_untyped_shifts(&arm.expr, untyped);
                }
            }
            ExprKind::ArrayLit(elems) => {
                for elem in elems {
                    self.note_untyped_shifts(elem, untyped);
                }
            }
            ExprKind::Binary { left, op: BinOpKind::Shl | BinOpKind::Shr, .. } => {
                let span = (expr.span.start, expr.span.end);
                if untyped {
                    self.untyped_shifts.insert(span);
                } else {
                    self.untyped_shifts.remove(&span);
                }
                self.note_untyped_shifts(left, untyped);
            }
            ExprKind::Binary { left, right, .. } => {
                self.note_untyped_shifts(left, untyped);
                self.note_untyped_shifts(right, untyped);
            }
            _ => {}
        }
    }

    fn type_integer_parts(&mut self, expr: &Expr, ty: &TypeKind) -> Option<ConstValue> {
        let parameter = self.is_bare_type_parameter(ty);
        if let Some(value) = crate::evaluation::literal_operand_value(expr) {
            if parameter {
                self.defer_integer_literals_for_type_parameter(expr, ty);
            } else if !self.errors.iter().any(|error| error.code == "S06" && error.span == expr.span) {
                self.check_integer_literal_range(expr, value, ty);
            }
            self.set_annotated_integer(expr.span, ty, None);
            return Some(ConstValue::Int(value as i64));
        }
        let value = match &expr.node {
            ExprKind::Group(inner) => self.type_integer_parts(inner, ty),
            ExprKind::Match { arms, .. } => {
                for arm in arms {
                    if !self.expr_diverges(&arm.expr) {
                        self.type_integer_parts(&arm.expr, ty);
                    }
                }
                None
            }
            ExprKind::ArrayLit(elems) => {
                let TypeKind::Array { elem_ty, .. } = ty else {
                    return None;
                };
                let element = self.resolve_type_aliases(&elem_ty.node);
                for elem in elems {
                    self.type_integer_parts(elem, &element);
                }
                None
            }
            ExprKind::Unary { op, expr: inner } => {
                let inner_value = self.type_integer_parts(inner, ty);
                if matches!(op, UnaryOpKind::Neg) {
                    self.check_arithmetic_op(expr.span, ArithmeticOp::Negate, Some(ty), None);
                    if let Some(value) = &inner_value {
                        let exact = Self::exact_integer_constant(value, ty).map(|value| -value);
                        self.check_constant_overflow(expr.span, "unary `-`", exact, Some(ty));
                    }
                }
                inner_value
                    .and_then(|value| Self::const_from_unary(op, value))
                    .map(|value| self.wrap_const_integer(value, Some(ty)))
            }
            ExprKind::Binary { left, op, right } => {
                let shifts = matches!(op, BinOpKind::Shl | BinOpKind::Shr);
                let left_value = self.type_integer_parts(left, ty);
                let (right_value, right_ty) = if shifts {
                    let count = self.latest_annotation(right.span);
                    (count.and_then(|count| count.const_value.clone()), count.and_then(|count| count.ty.clone()))
                } else {
                    (self.type_integer_parts(right, ty), Some(ty.clone()))
                };
                self.check_arithmetic_op(expr.span, ArithmeticOp::Binary(op.clone()), Some(ty), right_ty.as_ref());
                match (&left_value, &right_value) {
                    (Some(lhs), Some(rhs)) if !parameter => self.constant_of_integers(expr.span, op, lhs, rhs, ty),
                    _ => None,
                }
            }
            _ => None,
        };
        let value = value.filter(|_| !parameter);
        self.set_annotated_integer(expr.span, ty, Some(value.clone()));
        value
    }

    /// The value of `lhs op rhs` computed in the integer type `ty`; one that
    /// overflows is an error.
    fn constant_of_integers(
        &mut self,
        span: Span,
        op: &BinOpKind,
        lhs: &ConstValue,
        rhs: &ConstValue,
        ty: &TypeKind,
    ) -> Option<ConstValue> {
        if let (Some(a), Some(b)) = (Self::exact_integer_constant(lhs, ty), Self::exact_integer_constant(rhs, ty)) {
            let (name, exact) = match op {
                BinOpKind::Add => ("`+`", a.checked_add(b)),
                BinOpKind::Sub => ("`-`", a.checked_sub(b)),
                BinOpKind::Mul => ("`*`", Some(a.saturating_mul(b))),
                BinOpKind::Div if b != 0 => ("`/`", a.checked_div(b)),
                _ => ("", None),
            };
            self.check_constant_overflow(span, name, exact, Some(ty));
        }
        Self::const_from_binary(op, lhs, rhs, Some(ty)).map(|value| self.wrap_const_integer(value, Some(ty)))
    }

    /// Record `ty` for the integer expression at `span`, and its constant
    /// when `value` tells one.
    fn set_annotated_integer(&mut self, span: Span, ty: &TypeKind, value: Option<Option<ConstValue>>) {
        let Some(position) = self.latest_annotation_position(span) else {
            return;
        };
        let annotation = &mut self.annotated_exprs[position];
        annotation.ty = Some(ty.clone());
        let Some(value) = value else {
            return;
        };
        let value = value.filter(|_| annotation.const_value.is_some());
        annotation.const_value = value.clone();
        if let Some(evaluation) = self.constant_evaluations.iter().rposition(|evaluation| evaluation.span == span) {
            match value {
                Some(value) => self.constant_evaluations[evaluation].value = value,
                None => {
                    self.constant_evaluations.remove(evaluation);
                }
            }
        }
    }

    /// The value of the literal that `1 << n` or `256 >> n` shifts by a count
    /// that is no literal.
    fn shifted_literal(shift: &Expr) -> Option<i128> {
        let ExprKind::Binary { left, op: BinOpKind::Shl | BinOpKind::Shr, right } = &shift.node else {
            return None;
        };
        crate::evaluation::integer_literal_value(left)
            .filter(|_| crate::evaluation::integer_literal_value(right).is_none())
    }

    /// The type in which the cast `inner as target` computes shifts of
    /// literals. `(1 << n) as u8` keeps the low bits, which are the same in
    /// every type, so it shifts a `u8`. Arithmetic on shifts needs all bits:
    /// `((1 << n) - 1) as u32` is computed in `i64`, for a target of 64 bits
    /// in that type unless an operand does not fit it (`-(1 << n)` as a
    /// `u64`). For a target that is no integer type (`f64`) it is `i64`.
    fn cast_shift_type(&self, inner: &Expr, target: &TypeKind) -> Option<TypeKind> {
        let wide = |ty: &TypeKind| Self::integer_range(ty).is_some_and(|(_, max)| max > i128::from(u32::MAX));
        let shift = matches!(
            &strip_expr_groups(inner).node,
            ExprKind::Binary { left, op: BinOpKind::Shl | BinOpKind::Shr, .. }
                if crate::evaluation::integer_literal_value(left).is_some()
        );
        let own = Self::integer_range(target).is_some() && (shift || wide(target));
        own.then(|| target.clone())
            .into_iter()
            .chain([TypeKind::Int64])
            .find(|ty| self.shifts_literals_of(inner, ty))
    }

    /// Whether `expr` is a shift of a literal that fits `ty`, or arithmetic
    /// on, or a choice of, such shifts and literals.
    fn shifts_literals_of(&self, expr: &Expr, ty: &TypeKind) -> bool {
        let Some((min, max)) = Self::integer_range(ty) else {
            return false;
        };
        let expr = strip_expr_groups(expr);
        if let Some(value) = crate::evaluation::literal_operand_value(expr) {
            return (min..=max).contains(&value);
        }
        match &expr.node {
            ExprKind::Binary { left, op: BinOpKind::Shl | BinOpKind::Shr, .. } => self.shifts_literals_of(left, ty),
            ExprKind::Binary {
                left,
                op:
                    BinOpKind::Add
                    | BinOpKind::Sub
                    | BinOpKind::Mul
                    | BinOpKind::Div
                    | BinOpKind::Mod
                    | BinOpKind::BitAnd
                    | BinOpKind::BitOr
                    | BinOpKind::BitXor,
                right,
            } => self.shifts_literals_of(left, ty) && self.shifts_literals_of(right, ty),
            ExprKind::Unary { op: UnaryOpKind::Neg, expr: inner } => min < 0 && self.shifts_literals_of(inner, ty),
            ExprKind::Unary { op: UnaryOpKind::Not, expr: inner } => self.shifts_literals_of(inner, ty),
            ExprKind::Match { arms, .. } => {
                arms.iter().any(|arm| self.shifts_literals_of(&arm.expr, ty))
                    && arms.iter().all(|arm| self.expr_diverges(&arm.expr) || self.shifts_literals_of(&arm.expr, ty))
            }
            _ => false,
        }
    }

    /// Type the operands of an operator on two integers: an untyped one takes
    /// the type of the other, and two of them one that holds both.
    fn type_integers_beside_each_other(&mut self, op: &BinOpKind, left: (&Expr, &mut ExprEval), right: (&Expr, &mut ExprEval)) {
        let (left, left_eval) = left;
        let (right, right_eval) = right;
        let constant = |expr: &Expr| crate::evaluation::literal_operand_value(expr).is_some();
        if self.is_untyped_integer(left) && self.is_untyped_integer(right) {
            if !(constant(left) && constant(right))
                && let (Some(left_ty), Some(right_ty)) = (&left_eval.ty, &right_eval.ty)
                && let Some(joined) =
                    self.joined_integer_type((left_ty, IntegerSource::Computed), (right_ty, IntegerSource::Computed))
            {
                for (operand, eval) in [(left, left_eval), (right, right_eval)] {
                    eval.const_value = self.type_literals_together(operand, &joined);
                    eval.ty = Some(joined.clone());
                }
            }
            return;
        }
        if !self.computes_more_than(left, left_eval, right_eval) {
            self.integer_beside_integer(op, left, left_eval, right, right_eval);
        }
        if !self.computes_more_than(right, right_eval, left_eval) {
            self.integer_beside_integer(op, right, right_eval, left, left_eval);
        }
    }

    /// Whether `expr` is computed from literals in a type that holds every
    /// value of the other operand's: `x < (1 << n)` of an `i16` compares as
    /// `i32`, where the shift keeps its bits.
    fn computes_more_than(&self, expr: &Expr, eval: &ExprEval, other: &ExprEval) -> bool {
        let own = eval.ty.as_ref().map(|ty| self.resolve_type_aliases(ty));
        let beside = other.ty.as_ref().map(|ty| self.referent_type(ty));
        own.zip(beside).is_some_and(|(own, beside)| Self::extends_integer(&own, &beside))
            && self.integer_source(expr) == IntegerSource::Computed
    }

    /// `ty` without aliases, and the type that a reference refers to.
    fn referent_type(&self, ty: &TypeKind) -> TypeKind {
        match self.resolve_type_aliases(ty) {
            TypeKind::Ref { inner } | TypeKind::MutRef { inner } => self.resolve_type_aliases(&inner.node),
            ty => ty,
        }
    }

    /// The untyped integer `untyped` beside the integer `other` takes its
    /// type (`x + (1 << n)`, `m += 1 << n`, `x + 300`).
    fn integer_beside_integer(
        &mut self,
        op: &BinOpKind,
        untyped: &Expr,
        eval: &mut ExprEval,
        other: &Expr,
        other_eval: &ExprEval,
    ) {
        if crate::evaluation::literal_operand_value(untyped).is_some() || !self.is_untyped_integer(untyped) {
            self.integer_literal_beside_integer(op, untyped, eval, other, other_eval);
            return;
        }
        let Some(ty) = &other_eval.ty else {
            return;
        };
        let ty = match self.resolve_type_aliases(ty) {
            TypeKind::Ref { inner } | TypeKind::MutRef { inner } => self.resolve_type_aliases(&inner.node),
            ty => ty,
        };
        if Self::is_integer(&ty) || self.is_bare_type_parameter(&ty) {
            eval.const_value = self.type_untyped_integer(untyped, &ty);
            eval.ty = Some(ty);
        }
    }

    /// The integer literal `literal` beside the integer `other` of an
    /// operator takes the type of `other`, which it must fit: `m(1) | 256` of
    /// a `u8` was 257 (plan C20jm), `300 / x` was 300 and `n > -1` of a `u64`
    /// false (plan C20kc).
    fn integer_literal_beside_integer(
        &mut self,
        op: &BinOpKind,
        literal: &Expr,
        eval: &mut ExprEval,
        other: &Expr,
        other_eval: &ExprEval,
    ) {
        let mut parts = Vec::new();
        if !Self::integer_literal_parts(literal, &mut parts) || Self::integer_literal_parts(other, &mut Vec::new()) {
            return;
        }
        let Some(ty) = &other_eval.ty else {
            return;
        };
        let ty = match self.resolve_type_aliases(ty) {
            TypeKind::Ref { inner } | TypeKind::MutRef { inner } => self.resolve_type_aliases(&inner.node),
            ty => ty,
        };
        if Self::is_integer(&ty) {
            for (part, value) in parts {
                self.check_integer_literal_range(part, value, &ty);
            }
            eval.ty = Some(ty);
        } else if self.is_bare_type_parameter(&ty)
            && let TypeKind::Named { name, .. } = &ty
            // `==` and `!=` defer theirs with the comparison.
            && !matches!(op, BinOpKind::EqEq | BinOpKind::NotEq)
        {
            let bitwise = matches!(op, BinOpKind::BitAnd | BinOpKind::BitOr | BinOpKind::BitXor);
            for (part, value) in parts {
                if bitwise {
                    self.defer_integer_literal(part.span, name, value);
                } else {
                    self.defer_literal_operand(part.span, name, value);
                }
            }
            if bitwise {
                eval.ty = Some(ty);
            }
        }
    }

    fn check_integer_literal_range(&mut self, expr: &Expr, value: i128, ty: &TypeKind) {
        let Some((min, max)) = Self::integer_range(ty) else {
            return;
        };
        if value < min || value > max {
            self.push_error(
                expr.span,
                "S06",
                format!(
                    "integer literal {value} does not fit in `{ty}` (range {min}..={max}); use a value in range or an explicit `as` cast"
                ),
            );
        }
    }

    /// The integer literals `expr` may yield (itself, or an arm of an `if` or
    /// `match`) must fit the integer type `ty` it takes: `if c { 300 } else {
    /// 1 }` for a `u8` stored 300 in it (plan C20gb).
    fn check_literal_parts_range(&mut self, expr: &Expr, ty: &TypeKind) {
        let ty = self.resolve_type_aliases(ty);
        if !Self::is_integer(&ty) {
            return;
        }
        if let ExprKind::Match { arms, .. } = &strip_expr_groups(expr).node {
            for arm in arms {
                self.check_literal_parts_range(&arm.expr, &ty);
            }
            return;
        }
        if let Some(value) = crate::evaluation::integer_literal_value(expr)
            && !self.errors.iter().any(|error| error.code == "S06" && error.span == expr.span)
        {
            self.check_integer_literal_range(expr, value, &ty);
        }
    }

    /// Whether a value of `concrete` converts to `dyn trait_name`: a type
    /// implementing the trait, or a generic parameter bounded by it.
    pub(super) fn converts_to_dyn(&self, trait_name: &str, concrete: &TypeKind) -> bool {
        match concrete {
            TypeKind::Named { name, type_args }
                if type_args.is_empty() && self.is_bounded_generic_param(name, trait_name) =>
            {
                true
            }
            _ => self.types_compatible(
                &TypeKind::Dyn { trait_name: trait_name.to_string() },
                concrete,
            ),
        }
    }

    /// `name` is a generic parameter in scope with the bound `trait_name`.
    fn is_bounded_generic_param(&self, name: &str, trait_name: &str) -> bool {
        self.current_generic_params.iter().any(|params| params.iter().any(|param| param == name))
            && self.current_generic_bounds().iter().any(|(param, bound)| {
                param == name
                    && (bound == trait_name
                        || bound.rsplit('.').next() == trait_name.rsplit('.').next())
            })
    }

    /// Facts for closing calls through `fn` values (D-014): functions named
    /// as values, closure literal types, and calls whose callee is a value.
    fn record_function_value_facts(&mut self, expr: &Expr, result: &ExprEval) {
        let fn_typed = |ty: Option<&TypeKind>, analyzer: &Self| {
            ty.map(|ty| analyzer.resolve_type_aliases(ty))
                .filter(|ty| matches!(ty, TypeKind::Fn { .. }))
        };
        // `Type.method` named as a value has no lowering (codegen failed with
        // an internal error); reject it with a source fix instead.
        if let ExprKind::Field { object, name } = &expr.node
            && let ExprKind::Ident(type_name) = &object.node
            && self
                .resolve_symbol(type_name)
                .is_some_and(|symbol| symbol.kind == SymbolKind::TypeName)
            && self
                .resolve_symbol(&format!("{type_name}.{name}"))
                .is_some_and(|symbol| symbol.kind == SymbolKind::Function)
        {
            self.push_error(
                expr.span,
                "S06",
                format!(
                    "a method cannot be used as a function value yet; wrap it in a closure: `|value| {type_name}.{name}(value)`"
                ),
            );
            return;
        }
        match &expr.node {
            ExprKind::Ident(_) | ExprKind::Field { .. } => {
                let resolved_fn_ty = result
                    .ty
                    .as_ref()
                    .map(|ty| self.resolve_type_aliases(ty));
                if matches!(
                    resolved_fn_ty,
                    Some(TypeKind::Fn { .. } | TypeKind::CFn { .. })
                ) && let Some(name) = self
                    .latest_annotation(expr.span)
                    .and_then(|annotation| annotation.resolved_fn.clone())
                {
                    // A generic function named as a value has no
                    // specialization: its unspecialized template ran
                    // (`const k: fn() usize = sz;` of `fn sz[T]()`, and a
                    // declared `fn(&T)` matched another function's `T` by
                    // name, plan C20ft).
                    if !self.generic_params_for_function(&name).is_empty() {
                        self.push_error(
                            expr.span,
                            "S06",
                            format!(
                                "a generic function cannot be used as a function value yet: its type arguments are not known there; wrap it in a closure that calls it (`|x| {name}(x)`)"
                            ),
                        );
                        return;
                    }
                }
                if fn_typed(result.ty.as_ref(), self).is_some()
                    && let Some(name) = self
                        .latest_annotation(expr.span)
                        .and_then(|annotation| annotation.resolved_fn.clone())
                {
                    // A `fn` type carries no `unsafe` marker, so a value of
                    // an `unsafe fn` (also `@api`/`@syscall`, and a user
                    // `@intrinsic`, C20cm) would be callable from safe code
                    // (review of C20cm: `const f = hh; f(s.as_str())` freed
                    // a live `String`). Wrap the call in a closure instead.
                    // The runtime's own uses in std/prelude are reviewed
                    // (`__qo_preempt` as a signal handler).
                    // A `@repr(C)` callback value is itself unsafe to call.
                    let c_callback = self
                        .contextual_expected_types
                        .last()
                        .is_some_and(|expected| matches!(self.resolve_type_aliases(expected), TypeKind::CFn { .. }));
                    if self.resolve_symbol(&name).is_some_and(|symbol| symbol.unsafe_fn)
                        && !c_callback
                        && !self.is_standard_library_file_span(expr.span)
                    {
                        self.push_error(
                            expr.span,
                            "S11",
                            format!(
                                "unsafe function `{name}` cannot be used as a function value: a `fn` value is called without `unsafe`; wrap the call in a closure with an `unsafe` block"
                            ),
                        );
                    }
                    self.function_value_uses.push((expr.span, name.clone()));
                    self.address_taken_functions.insert(name);
                }
            }
            ExprKind::Call { callee, .. } => {
                let callee_ty = self
                    .latest_annotation(callee.span)
                    .and_then(|annotation| annotation.ty.clone());
                if let Some(ty) = fn_typed(callee_ty.as_ref(), self) {
                    self.record_function_value_call_site(expr.span, ty);
                }
            }
            _ => {}
        }
    }

    /// Where to report an error about call argument `arg`: a hidden `qo`
    /// argument's is shown on the argument as written (`parse_qo`).
    fn written_argument_span(&self, arg: &Expr) -> Span {
        match &arg.node {
            ExprKind::Ident(name) if crate::parser::ast::is_qo_argument_name(name) => {
                self.qo_argument_spans.get(name).copied().unwrap_or(arg.span)
            }
            _ => arg.span,
        }
    }

    /// `check_expr_compat` for a call argument (see `checking_call_argument`).
    /// The type parameters of a user `index` (the impl's own names, as in
    /// `impl Index[U, E] for W[U]`) and what the receiver binds them to.
    fn index_receiver_substitution(
        &self,
        mangled: &str,
        sym: &Symbol,
        object_ty: Option<&TypeKind>,
    ) -> (Vec<String>, std::collections::HashMap<String, TypeKind>) {
        let mut substitution = std::collections::HashMap::new();
        let Some(object_ty @ TypeKind::Named { name, .. }) = object_ty else {
            return (Vec::new(), substitution);
        };
        let mut generic_params = self.generic_params_for_function(mangled);
        if generic_params.is_empty() {
            generic_params = self.struct_generic_params.get(name.as_str()).cloned().unwrap_or_default();
        }
        if let Some(receiver_ty) = sym.params.first() {
            let receiver_ty = match receiver_ty {
                TypeKind::Ref { inner } | TypeKind::MutRef { inner } => &inner.node,
                other => other,
            };
            self.infer_call_subst(receiver_ty, object_ty, &generic_params, &mut substitution);
        }
        (generic_params, substitution)
    }

    fn check_argument_compat(&mut self, expr: &Expr, expected: &TypeKind, actual: &TypeKind) -> bool {
        // A rejected `qo` argument binds an error value; its error is
        // reported where it is bound (`check_qo_argument`).
        let qo_argument = match &expr.node {
            ExprKind::Ident(name) if crate::parser::ast::is_qo_argument_name(name) => {
                if matches!(self.resolve_type_aliases(actual), TypeKind::Error) {
                    return true;
                }
                self.qo_argument_spans.get(name).copied()
            }
            _ => None,
        };
        let reported = self.errors.len();
        if self.is_variadic_buffer_reference(expr)
            && matches!(
                self.resolve_type_aliases(expected),
                TypeKind::MutRef { inner }
                    if matches!(self.resolve_type_aliases(&inner.node), TypeKind::Slice { .. })
            )
        {
            self.push_error(
                self.written_argument_span(expr),
                "S07",
                "cannot pass a variadic buffer reference as `&[T]!`; write its elements locally instead".to_string(),
            );
            return true;
        }
        let previous = std::mem::replace(&mut self.checking_call_argument, true);
        let compatible = self.check_expr_compat(expr, expected, actual);
        self.checking_call_argument = previous;
        // A hidden `qo` argument's errors are shown on the argument as
        // written, not on its zero-width reference.
        if let Some(span) = qo_argument {
            for error in &mut self.errors[reported..] {
                error.span = span;
            }
        }
        compatible
    }

    /// The trait object (or array of them) expected of arms or elements of
    /// the different types `current` and `got`: each is converted to it.
    fn joining_trait_object(
        &self,
        expected: Option<&TypeKind>,
        current: &TypeKind,
        got: &TypeKind,
    ) -> Option<TypeKind> {
        let expected = expected.filter(|expected| self.array_holds_dyn(expected))?;
        (!self.array_holds_dyn(current) && !self.types_compatible(current, got)).then(|| expected.clone())
    }

    /// Whether a fixed array's innermost element is a trait object.
    fn array_holds_dyn(&self, ty: &TypeKind) -> bool {
        let mut ty = self.resolve_type_aliases(ty);
        while let TypeKind::Array { elem_ty, .. } = ty {
            ty = self.resolve_type_aliases(&elem_ty.node);
        }
        matches!(ty, TypeKind::Dyn { .. })
    }

    /// Whether a fixed array's innermost element is a float (`[f64; N]`,
    /// `[[f32; 2]; 2]`).
    fn array_holds_float(&self, ty: &TypeKind) -> bool {
        let mut ty = self.resolve_type_aliases(ty);
        let mut is_array = false;
        while let TypeKind::Array { elem_ty, .. } = ty {
            is_array = true;
            ty = self.resolve_type_aliases(&elem_ty.node);
        }
        is_array && Self::is_float(&ty)
    }

    /// Whether `value as target` converts a `source` value (both with
    /// aliases resolved).
    pub(super) fn cast_is_allowed(&self, source: &TypeKind, target: &TypeKind) -> bool {
        match source {
            src if Self::is_integer(src) && Self::is_integer(target) => true,
            src if Self::is_float(src) && Self::is_float(target) => true,
            // Cross-family casts round (to float) or truncate and
            // saturate (to integer); f16 has no conversion lowering.
            src
                if (Self::is_integer(src)
                    && matches!(target, TypeKind::Float32 | TypeKind::Float64))
                    || (matches!(src, TypeKind::Float32 | TypeKind::Float64)
                        && Self::is_integer(target)) =>
            {
                true
            }
            src
                if (Self::is_integer(src) || matches!(src, TypeKind::RawPtr { .. }))
                    && matches!(target, TypeKind::CFn { .. }) =>
            {
                true
            }
            TypeKind::CFn { .. }
                if Self::is_integer(target)
                    || matches!(target, TypeKind::RawPtr { .. }) =>
            {
                true
            }
            // No reference casts (C20ev): adding `!` writes through a
            // shared borrow, dropping it or changing what the
            // reference points to (`p as &G!` of `p: &F!` stores a
            // `fn(&String!)` in a `fn(&String)` slot) breaks the
            // types, and an identity cast changes nothing but hid
            // the operand's loans from the borrow checker.
            TypeKind::Ref { .. } | TypeKind::MutRef { .. }
                if matches!(target, TypeKind::Ref { .. } | TypeKind::MutRef { .. }) =>
            {
                false
            }
            // As the implicit conversion: parameters exact, the
            // result may lend `&T!` as `&T`.
            src @ TypeKind::Fn { .. } if matches!(target, TypeKind::Fn { .. }) => {
                self.result_lends_as(target, &self.resolve_type_aliases(src))
            }
            src @ TypeKind::CFn { .. }
                if matches!(target, TypeKind::CFn { .. }) =>
            {
                self.types_have_same_exact_runtime_shape(
                    &self.resolve_type_aliases(src),
                    target,
                )
            }
            // Aggregates and trait objects cast only to the same
            // representation: a cast emits no conversion, so `[G; 1]
            // as [F; 1]`, `Option[G] as Option[F]`, `a as B` of
            // unrelated structs, `[d] as [K; 1]` of a `dyn` element or
            // `[5, 0] as [bool; 2]` would reinterpret the value.
            src @ (TypeKind::Named { .. }
            | TypeKind::Array { .. }
            | TypeKind::Slice { .. }
            | TypeKind::FlexibleArray { .. }
            | TypeKind::Dyn { .. }) if std::mem::discriminant(src) == std::mem::discriminant(target) => {
                // An operand already in error was reported once.
                type_contains_error(src)
                    || type_contains_error(target)
                    || self.types_have_same_exact_runtime_shape(target, src)
            }
            src
                if !matches!(
                    src,
                    TypeKind::Ref { .. }
                        | TypeKind::MutRef { .. }
                        | TypeKind::Fn { .. }
                        | TypeKind::CFn { .. }
                ) && std::mem::discriminant(src)
                    == std::mem::discriminant(target) =>
            {
                true
            }
            _ => false,
        }
    }

    fn check_expr_compat(&mut self, expr: &Expr, expected: &TypeKind, actual: &TypeKind) -> bool {
        let compatible = self.check_expr_compat_in_template(expr, expected, actual);
        if compatible && !self.current_generic_params.is_empty() {
            self.defer_checked_value(expr, expected, actual);
        }
        compatible
    }

    /// `types_compatible` for a value beside others (arms, elements), also
    /// checked per specialization.
    fn compatible_in_template(&mut self, expr: &Expr, expected: &TypeKind, actual: &TypeKind) -> bool {
        let compatible = self.types_compatible(expected, actual);
        if compatible {
            self.defer_checked_value(expr, expected, actual);
        }
        compatible
    }

    /// Defers what the template check accepted to the specializations. The
    /// elements of an array literal and the arms of an `if` or `match` take
    /// the expected type one by one.
    fn defer_checked_value(&mut self, expr: &Expr, expected: &TypeKind, actual: &TypeKind) {
        // A literal takes the expected type (`defer_integer_literals_as`).
        if crate::evaluation::integer_literal_value(expr).is_some() {
            return;
        }
        // A float literal is a value of any float type.
        if crate::evaluation::is_float_literal_expression(expr) {
            self.defer_value_use(expr.span, ValueUse::FloatLiteral, expected, actual);
            return;
        }
        // A loaded reference is used as its referent.
        let annotation = self.latest_annotation(expr.span);
        if let Some(loaded) = annotation
            .filter(|annotation| annotation.auto_deref)
            .and_then(|annotation| annotation.ty.clone())
        {
            self.defer_value_use(expr.span, ValueUse::Convert, expected, &loaded);
            return;
        }
        let part_type = |analyzer: &Self, part: &Expr| {
            analyzer.latest_annotation(part.span).and_then(|annotation| annotation.ty.clone())
        };
        match &strip_expr_groups(expr).node {
            ExprKind::ArrayLit(elems) => {
                if let TypeKind::Array { elem_ty, .. } = self.resolve_type_aliases(expected)
                    && let Some(types) = elems.iter().map(|elem| part_type(self, elem)).collect::<Option<Vec<_>>>()
                {
                    for (elem, own) in elems.iter().zip(&types) {
                        self.defer_checked_value(elem, &elem_ty.node, own);
                    }
                    return;
                }
            }
            ExprKind::Match { arms, .. } => {
                if let Some(types) = arms.iter().map(|arm| part_type(self, &arm.expr)).collect::<Option<Vec<_>>>() {
                    for (arm, own) in arms.iter().zip(&types) {
                        self.defer_checked_value(&arm.expr, expected, own);
                    }
                    return;
                }
            }
            _ => {}
        }
        self.defer_value_use(expr.span, ValueUse::Convert, expected, actual);
    }

    fn check_expr_compat_in_template(&mut self, expr: &Expr, expected: &TypeKind, actual: &TypeKind) -> bool {
        // Only the argument itself converts, not values nested inside it.
        let call_argument = std::mem::replace(&mut self.checking_call_argument, false);
        let allow_variadic_binding =
            std::mem::replace(&mut self.allowing_variadic_buffer_binding, false);
        // The last check of an expression decides whether it is lent on
        // shared, and whether a view is loaded out of it (a speculative
        // earlier check does not).
        self.shared_reference_arguments.remove(&(expr.span.start, expr.span.end));
        if let Some(annotation) = self
            .annotated_exprs
            .iter_mut()
            .rev()
            .find(|annotation| annotation.span == expr.span)
        {
            annotation.exclusive_view_lend = false;
        }
        let expected_resolved = self.resolve_type_aliases(expected);
        let actual_resolved = self.resolve_type_aliases(actual);
        if !allow_variadic_binding
            && self.is_variadic_buffer_reference(expr)
            && !matches!(expected_resolved, TypeKind::Ref { .. })
        {
            self.push_error(
                self.written_argument_span(expr),
                "S07",
                "cannot escape a variadic buffer reference (`&items!`); bind it to a local variable and write its elements locally (`r[i] = ...`)".to_string(),
            );
            return true;
        }
        // The null pointer constant (`0`; `[0, 0]` for `[CB; 2]`).
        if self.is_nullable_pointer(&expected_resolved) && self.null_constant_fits(expr, &expected_resolved) {
            return true;
        }
        // `[K { .. }]` for `[dyn Val; 1]`: each element converts to its own
        // trait object. An array value of concrete elements (`= a` of `a: [K;
        // 1]`) keeps the concrete layout, so it does not convert (C20fc: the
        // trait object reads went out of bounds).
        if let (
            TypeKind::Array { elem_ty: expected_elem, len: expected_len },
            TypeKind::Array { len: actual_len, .. },
        ) = (&expected_resolved, &actual_resolved)
            && self.array_holds_dyn(&expected_resolved)
            && !self.array_holds_dyn(&actual_resolved)
        {
            let mut literal = expr;
            while let ExprKind::Group(inner) = &literal.node {
                literal = inner;
            }
            let ExprKind::ArrayLit(elems) = &literal.node else {
                return false;
            };
            if expected_len != actual_len {
                return false;
            }
            // An element already reported (`[K { .. }, Array.new()]`) does
            // not report the whole literal again.
            if self
                .errors
                .iter()
                .any(|error| error.span.start >= literal.span.start && error.span.end <= literal.span.end)
            {
                return true;
            }
            let expected_elem = expected_elem.node.clone();
            let mut compatible = true;
            for elem in elems {
                let Some(own) = self.latest_annotation(elem.span).and_then(|annotation| annotation.ty.clone()) else {
                    continue;
                };
                compatible &= self.check_expr_compat(elem, &expected_elem, &own);
            }
            if compatible {
                for annotation in self.annotated_exprs.iter_mut().rev() {
                    if annotation.span == literal.span || annotation.span == expr.span {
                        annotation.ty = Some(expected_resolved.clone());
                    }
                }
            }
            return compatible;
        }
        if Self::is_integer(&expected_resolved)
            && Self::is_integer(&actual_resolved)
            && let Some(value) = crate::evaluation::integer_literal_value(expr)
        {
            self.check_integer_literal_range(expr, value, &expected_resolved);
            return true;
        }
        // `f(1 << n)` and `R { a: x, b: 1 << n }` compute the argument or
        // field in its own type.
        if self.innermost_is_integer(&actual_resolved)
            && (self.innermost_is_integer(&expected_resolved) || self.is_bare_type_parameter(&expected_resolved))
            && crate::evaluation::integer_literal_value(expr).is_none()
            && self.is_untyped_integer(expr)
            && self.array_lengths_match(&expected_resolved, &actual_resolved)
        {
            self.type_untyped_integer(expr, &expected_resolved);
            return true;
        }
        if Self::is_integer(&actual_resolved) {
            self.check_literal_parts_range(expr, &expected_resolved);
        }
        // Numbers and bools convert only with `as`: no implicit change of
        // width, signedness, family or truthiness (the slot is not converted).
        let numeric_kind = |ty: &TypeKind| {
            if Self::is_integer(ty) || Self::is_float(ty) || matches!(ty, TypeKind::Bool) {
                Some(std::mem::discriminant(ty))
            } else {
                None
            }
        };
        // An integer literal expression taken as a float is that float
        // (`const y: f64 = 2`): codegen emits the float constant (C20fq).
        if Self::is_float(&expected_resolved) && Self::is_integer(&actual_resolved) {
            self.retype_float_literals(expr, &expected_resolved);
        }
        if Self::is_integer(&actual_resolved) || matches!(actual_resolved, TypeKind::Array { .. }) {
            self.defer_integer_literals_for_type_parameter(expr, &expected_resolved);
        }
        // A literal array of numbers checks each element as a number
        // (`[1, 2]` for `[f64; 2]` takes the floats; `[n]` of `n: i64` is
        // S01): array types compare their numeric elements loosely (C20fq).
        // The lengths still match exactly at every level, or the declared
        // layout would read slots the literal never wrote (`[i64; 4]` from
        // `[1, 2]`, `[[i64; 3]; 1]` from `[[1]]`).
        if let (TypeKind::Array { elem_ty: expected_elem, len: expected_len }, TypeKind::Array { .. }) =
            (&expected_resolved, &actual_resolved)
            && let ExprKind::ArrayLit(elems) = &{
                let mut inner = expr;
                while let ExprKind::Group(group) = &inner.node {
                    inner = group;
                }
                inner
            }
            .node
            && {
                let mut innermost = self.resolve_type_aliases(&expected_elem.node);
                while let TypeKind::Array { elem_ty, .. } = innermost {
                    innermost = self.resolve_type_aliases(&elem_ty.node);
                }
                Self::is_integer(&innermost) || Self::is_float(&innermost) || matches!(innermost, TypeKind::Bool)
            }
            // An element the checker did not type is left to the exact
            // comparison below.
            && let Some(element_types) = elems
                .iter()
                .map(|elem| self.latest_annotation(elem.span).and_then(|annotation| annotation.ty.clone()))
                .collect::<Option<Vec<_>>>()
        {
            if u64::try_from(elems.len()).ok() != Some(*expected_len)
                || !self.array_lengths_match(&expected_resolved, &actual_resolved)
            {
                return false;
            }
            let expected_elem = expected_elem.node.clone();
            let mut compatible = true;
            for (elem, own) in elems.iter().zip(&element_types) {
                compatible &= self.check_expr_compat(elem, &expected_elem, own);
            }
            if compatible
                && let Some(annotation) =
                    self.annotated_exprs.iter_mut().rev().find(|annotation| annotation.span == expr.span)
            {
                annotation.ty = Some(expected_resolved.clone());
            }
            return compatible;
        }
        // A non-literal integer array (`b: [i32; 2]`) does not convert to a
        // float array (`[f64; 2]`): its element bits would be read as floats
        // (C20fq). A `match`/`if` yielding float arrays checks each arm.
        if let (TypeKind::Array { .. }, TypeKind::Array { .. }) = (&expected_resolved, &actual_resolved)
            && self.array_holds_float(&expected_resolved)
            && !self.array_holds_float(&actual_resolved)
        {
            let mut inner = expr;
            while let ExprKind::Group(group) = &inner.node {
                inner = group;
            }
            if let ExprKind::Match { arms, .. } = &inner.node {
                if !self.array_lengths_match(&expected_resolved, &actual_resolved) {
                    return false;
                }
                let mut compatible = true;
                for arm in arms {
                    let Some(arm_ty) = self
                        .latest_annotation(arm.expr.span)
                        .and_then(|annotation| annotation.ty.clone())
                    else {
                        compatible = false;
                        continue;
                    };
                    if matches!(self.resolve_type_aliases(&arm_ty), TypeKind::Never) {
                        continue;
                    }
                    compatible &= self.check_expr_compat(&arm.expr, &expected_resolved, &arm_ty);
                }
                if compatible {
                    for annotation in self.annotated_exprs.iter_mut().rev() {
                        if annotation.span == inner.span || annotation.span == expr.span {
                            annotation.ty = Some(expected_resolved.clone());
                        }
                    }
                }
                return compatible;
            }
            return false;
        }
        // The elements of an array value convert no more than a number does:
        // `[u32; 2]` is no `[u8; 2]` (plan C20kb).
        if matches!((&expected_resolved, &actual_resolved), (TypeKind::Array { .. }, TypeKind::Array { .. }))
            && !matches!(strip_expr_groups(expr).node, ExprKind::Match { .. })
            && let (Some(expected_number), Some(actual_number)) =
                (self.innermost_integer(&expected_resolved), self.innermost_integer(&actual_resolved))
            && !Self::integer_widens(&actual_number, &expected_number)
        {
            return false;
        }
        if let (Some(expected_kind), Some(actual_kind)) =
            (numeric_kind(&expected_resolved), numeric_kind(&actual_resolved))
            && expected_kind != actual_kind
            && !(Self::is_float(&expected_resolved)
                && (crate::evaluation::integer_literal_value(expr).is_some()
                    || crate::evaluation::is_float_literal_expression(expr)))
            && !self.literal_branches_fit(expr, &expected_resolved)
            && !Self::integer_widens(&actual_resolved, &expected_resolved)
            && !(Self::is_float(&expected_resolved) && Self::is_float(&actual_resolved)
                && !matches!(expected_resolved, TypeKind::Float32 | TypeKind::Float16))
        {
            let hint = if matches!(expected_resolved, TypeKind::Bool) {
                "compare explicitly, for example `value != 0`".to_string()
            } else if matches!(actual_resolved, TypeKind::Bool) {
                format!("convert explicitly with `if flag {{ 1 }} else {{ 0 }}`")
            } else {
                format!("convert explicitly with `as {expected_resolved}`")
            };
            self.push_error(
                expr.span,
                "S01",
                format!("expected `{expected_resolved}`, found `{actual_resolved}`; {hint}"),
            );
            return true;
        }
        // `&x` passes as `*T`, `&x!` as `*T` or `*T!`: a raw pointer is
        // writable only when the borrow is exclusive.
        if let (
            TypeKind::RawPtr {
                inner: expected_inner,
                exclusive,
            },
            TypeKind::Ref {
                inner: actual_inner,
            }
            | TypeKind::MutRef {
                inner: actual_inner,
            },
        ) = (&expected_resolved, &actual_resolved)
        {
            let borrowed_exclusively = matches!(actual_resolved, TypeKind::MutRef { .. });
            // A multi-slot local (`[T; N]`, `str`) lives in a register block
            // whose words are not laid out like memory: a raw pointer to it
            // would read the wrong words.
            let pointee = self.resolve_type_aliases(&actual_inner.node);
            if address_of_ident(expr).is_some()
                && crate::runtime_layout::runtime_value_layout(&pointee)
                    .slot_count()
                    .is_some_and(|slots| slots > 1)
            {
                self.push_error(
                    expr.span,
                    "S06",
                    format!(
                        "a raw pointer cannot point at a local `{pointee}`: multi-slot locals are not laid out in memory; allocate the value (for example with `core.malloc`) or pass a reference"
                    ),
                );
                return true;
            }
            return address_of_ident(expr).is_some()
                && (!*exclusive || borrowed_exclusively)
                && self.types_have_same_runtime_shape(&expected_inner.node, &actual_inner.node);
        }
        if let (
            TypeKind::CFn {
                params: expected_params,
                return_ty: expected_return,
            },
            TypeKind::Fn {
                params: actual_params,
                return_ty: actual_return,
            },
        ) = (&expected_resolved, &actual_resolved)
        {
            let signature_matches = expected_params.len() == actual_params.len()
                && expected_params
                    .iter()
                    .zip(actual_params)
                    .all(|(expected, actual)| {
                        self.types_have_same_exact_runtime_shape(&expected.node, &actual.node)
                    })
                && self.types_have_same_exact_runtime_shape(&expected_return.node, &actual_return.node);
            let resolved_function = self
                .latest_annotation(expr.span)
                .and_then(|annotation| annotation.resolved_fn.clone())
                .or_else(|| match &expr.node {
                    ExprKind::Ident(name) => self.resolve_bare_fn_name(name),
                    _ => None,
                });
            let exported = resolved_function
                .and_then(|resolved| self.resolve_symbol(&resolved))
                .is_some_and(|symbol| symbol.attributes.iter().any(|attr| attr == "export"));
            if signature_matches && exported {
                for annotation in self.annotated_exprs.iter_mut().rev() {
                    if annotation.span.start == expr.span.start
                        && annotation.span.end == expr.span.end
                    {
                        annotation.ty = Some(expected_resolved);
                        annotation.c_abi_function = true;
                        break;
                    }
                }
                return true;
            }
            return false;
        }
        // `[r]` of `&X!` elements passed for `[&X; N]`: each element lends
        // as an argument does, and the literal is built as `[&X; N]` (C20ey).
        if let (
            TypeKind::Array { elem_ty: expected_elem, len: expected_len },
            TypeKind::Array { elem_ty: actual_elem, len: actual_len },
        ) = (&expected_resolved, &actual_resolved)
            && expected_len == actual_len
            && let ExprKind::ArrayLit(elems) = &Self::view_lend_target(expr).node
            && self.exclusive_elements_lend_as(&actual_elem.node, &expected_elem.node)
        {
            let shared = expected_elem.node.clone();
            // Each element lends by its own type: a diverging one (`!`, whose
            // value may be an unlent `&X!`: C20fb) or another type rejects.
            let element_types: Vec<Option<TypeKind>> = elems
                .iter()
                .map(|elem| {
                    self.annotated_exprs
                        .iter()
                        .rev()
                        .find(|annotation| annotation.span == elem.span)
                        .and_then(|annotation| annotation.ty.clone())
                })
                .collect();
            let compatible = elems.iter().zip(&element_types).all(|(elem, own)| {
                own.as_ref().is_some_and(|own| {
                    self.exclusive_elements_lend_as(own, &shared)
                        && self.check_expr_compat(elem, &shared, own)
                })
            });
            if compatible {
                let literal = Self::view_lend_target(expr).span;
                for annotation in self.annotated_exprs.iter_mut().rev() {
                    if annotation.span == literal || annotation.span == expr.span {
                        annotation.ty = Some(expected_resolved.clone());
                    }
                }
            }
            return compatible;
        }
        match (&expected_resolved, &actual_resolved) {
            // `&Concrete` passed for `&dyn Trait`: codegen builds a trait
            // object that borrows the value for the call (В34).
            (TypeKind::Ref { inner: expected_inner }, TypeKind::Ref { inner: actual_inner })
                if call_argument
                    && let TypeKind::Dyn { trait_name } =
                        self.resolve_type_aliases(&expected_inner.node)
                    && let concrete @ TypeKind::Named { .. } =
                        self.resolve_type_aliases(&actual_inner.node)
                    && self.converts_to_dyn(&trait_name, &concrete) =>
            {
                if let Some(annotation) = self
                    .annotated_exprs
                    .iter_mut()
                    .rev()
                    .find(|annotation| annotation.span == expr.span)
                {
                    annotation.dyn_coercion = Some(trait_name.clone());
                }
                self.borrowed_dyn_arguments.push(expr.span);
                self.request_dyn_vtable_methods(&trait_name, &concrete);
                return true;
            }
            (TypeKind::Dyn { trait_name }, TypeKind::Named { .. })
                if self.types_compatible(&expected_resolved, &actual_resolved) =>
            {
                let trait_name = trait_name.clone();
                // The trait object's vtable references every trait method of
                // the concrete type, called directly or not.
                self.request_dyn_vtable_methods(&trait_name, &actual_resolved);
                if let Some(annotation) = self
                    .annotated_exprs
                    .iter_mut()
                    .rev()
                    .find(|annotation| annotation.span == expr.span)
                {
                    annotation.dyn_coercion = Some(trait_name);
                }
                return true;
            }
            // A bounded generic parameter `T: Trait` becomes `dyn Trait`:
            // each specialization converts its concrete type (В34).
            (TypeKind::Dyn { trait_name }, TypeKind::Named { name, .. })
                if self.is_bounded_generic_param(name, trait_name) =>
            {
                let trait_name = trait_name.clone();
                self.request_dyn_vtable_methods(&trait_name, &actual_resolved);
                if let Some(annotation) = self
                    .annotated_exprs
                    .iter_mut()
                    .rev()
                    .find(|annotation| annotation.span == expr.span)
                {
                    annotation.dyn_coercion = Some(trait_name);
                }
                return true;
            }
            (TypeKind::Named { name, .. }, TypeKind::Dyn { trait_name })
                if !self
                    .current_generic_params
                    .iter()
                    .any(|params| params.contains(name)) =>
            {
                // A trait object does not convert back to a concrete type.
                self.push_error(
                    expr.span,
                    "S01",
                    format!(
                        "expected `{expected_resolved}`, found `dyn {trait_name}`; a trait object cannot be used as its concrete type"
                    ),
                );
                return true;
            }
            _ => {}
        }
        if let TypeKind::Ref { inner } | TypeKind::MutRef { inner } = &actual_resolved
            && !matches!(
                expected_resolved,
                TypeKind::Ref { .. } | TypeKind::RawPtr { .. }
            )
            && Self::is_autoderef_value(&expected_resolved)
            // An exclusive reference is never loaded out of a shared one
            // (`&&String!` for `&String!`): two shared copies would give two
            // aliasing `&String!`.
            && !(matches!(expected_resolved, TypeKind::MutRef { .. })
                && matches!(actual_resolved, TypeKind::Ref { .. }))
            && self.types_have_same_exact_runtime_shape(&expected_resolved, &inner.node)
        {
            self.mark_auto_deref(expr);
            return true;
        }
        match (&expected_resolved, &actual_resolved) {
            (
                TypeKind::Ref {
                    inner: expected_inner,
                },
                TypeKind::Ref {
                    inner: actual_inner,
                }
                | TypeKind::MutRef {
                    inner: actual_inner,
                },
            ) => {
                if !self.types_have_same_exact_runtime_shape(&expected_inner.node, &actual_inner.node) {
                    return false;
                }
                if matches!(actual_resolved, TypeKind::MutRef { .. }) {
                    // `&r!` lent on shared: the callee cannot write through it.
                    self.shared_reference_arguments.insert((expr.span.start, expr.span.end));
                    // `&X` of a `str` view chain is the view itself, not a
                    // pointer to it: codegen loads it (C20ey). A spread
                    // forwards its slice whole, with nothing to load.
                    if self.pointee_may_be_str_view(&actual_inner.node) {
                        if matches!(Self::view_lend_target(expr).node, ExprKind::Spread(_)) {
                            return false;
                        }
                        self.mark_exclusive_view_lend(expr);
                    }
                }
                return true;
            }
            (
                TypeKind::MutRef {
                    inner: expected_inner,
                },
                TypeKind::MutRef {
                    inner: actual_inner,
                },
            ) => {
                return self
                    .types_have_same_exact_runtime_shape(&expected_inner.node, &actual_inner.node);
            }
            _ => {}
        }
        if matches!(
            expected_resolved,
            TypeKind::Ref { .. } | TypeKind::MutRef { .. }
        ) && !matches!(
            actual_resolved,
            TypeKind::Ref { .. } | TypeKind::MutRef { .. } | TypeKind::Str
        ) {
            return false;
        }
        self.types_compatible(&expected_resolved, &actual_resolved)
    }

    /// Mark binary operands for auto-deref when one side is a reference and the
    /// other side is a value-like type. Both sides are compared after stripping
    /// a single reference level so `&u64 + u64` loads the referenced value.
    fn mark_binary_autoderef(
        &mut self,
        left: &Expr,
        left_ty: &Option<TypeKind>,
        right: &Expr,
        right_ty: &Option<TypeKind>,
    ) {
        let (Some(l), Some(r)) = (left_ty, right_ty) else {
            return;
        };
        let dl = Self::autoderef_type(l.clone());
        let dr = Self::autoderef_type(r.clone());
        // A reference to a pointer beside an integer compares the pointer
        // with the null constant (`r == 0` with `r: &CB`), not the
        // reference: integers do not convert to pointers (C20ff).
        let pointer_behind_reference = |ty: &TypeKind| match self.resolve_type_aliases(ty) {
            TypeKind::Ref { inner } | TypeKind::MutRef { inner } => matches!(
                self.resolve_type_aliases(&inner.node),
                TypeKind::RawPtr { .. } | TypeKind::CFn { .. }
            ),
            _ => false,
        };
        let integer = |ty: &TypeKind| Self::is_integer(&self.resolve_type_aliases(ty));
        let load_left = (pointer_behind_reference(l) && integer(r))
            || (matches!(l, TypeKind::Ref { .. } | TypeKind::MutRef { .. })
                && Self::is_autoderef_value(&dr)
                && self.types_compatible(&dr, &dl));
        let load_right = (pointer_behind_reference(r) && integer(l))
            || (matches!(r, TypeKind::Ref { .. } | TypeKind::MutRef { .. })
                && Self::is_autoderef_value(&dl)
                && self.types_compatible(&dl, &dr));
        if load_left {
            self.mark_auto_deref(left);
        }
        if load_right {
            self.mark_auto_deref(right);
        }
    }

    /// Whether the scrutinee is an enum with a variant called `variant`.
    fn scrutinee_has_variant(&self, scrutinee_ty: &Option<TypeKind>, variant: &str) -> bool {
        match scrutinee_ty.as_ref().map(|ty| self.resolve_type_aliases(ty)) {
            Some(TypeKind::Named { name, .. }) => {
                self.enums.get(&name).is_some_and(|info| info.variants.contains_key(variant))
            }
            _ => false,
        }
    }

    /// The module constant `module.name` written in a pattern.
    fn qualified_const_pattern(&self, module: &str, name: &str) -> Option<String> {
        let is_const = |symbol: &Symbol| symbol.attributes.iter().any(|attribute| attribute == "module_const");
        let mut candidates = vec![format!("{module}.{name}")];
        if let Some(symbol) = self.resolve_symbol(module)
            && symbol.is_import
            && let Some(path) = symbol.import_path.as_deref()
        {
            candidates.push(format!("{path}.{name}"));
            if let Some(mangled) = super::declare::mangle_import_path(&format!("{path}.{name}")) {
                candidates.push(mangled);
            }
        }
        candidates
            .into_iter()
            .find(|candidate| self.resolve_symbol(candidate).is_some_and(|symbol| is_const(&symbol)))
    }

    /// Record a pattern naming module constant `resolved` (rewritten into a
    /// literal pattern before the final analysis) and check its type.
    fn note_const_pattern(&mut self, pattern: &Pattern, resolved: &str, scrutinee_ty: &Option<TypeKind>) {
        self.const_patterns.push((pattern.span, resolved.to_string()));
        let symbol = self.resolve_symbol(resolved);
        let constant_ty = symbol.as_ref().and_then(|symbol| symbol.ty.clone());
        let constant_value = symbol.and_then(|symbol| symbol.const_value);
        if let (Some(constant_ty), Some(scrutinee)) = (constant_ty, scrutinee_ty.as_ref()) {
            let scrutinee = self.resolve_type_aliases(scrutinee);
            let constant = self.resolve_type_aliases(&constant_ty);
            // An integer constant of another integer type matches only when
            // its value is a value of the scrutinee's type.
            if Self::is_integer(&scrutinee)
                && Self::is_integer(&constant)
                && let (Some(ConstValue::Int(raw)), Some((low, high)), Some((constant_low, _))) = (
                    constant_value,
                    Self::integer_range(&scrutinee),
                    Self::integer_range(&constant),
                )
            {
                let value = if constant_low == 0 { i128::from(raw as u64) } else { i128::from(raw) };
                if value < low || value > high {
                    self.push_error(
                        pattern.span,
                        "S01",
                        format!("constant pattern `{resolved}` = {value} is out of range for `{scrutinee}`"),
                    );
                }
                return;
            }
            let compatible = matches!(scrutinee, TypeKind::Error)
                || (Self::is_integer(&scrutinee) && Self::is_integer(&constant))
                || (Self::is_float(&scrutinee) && Self::is_float(&constant))
                || (matches!(scrutinee, TypeKind::Bool) && matches!(constant, TypeKind::Bool))
                || (is_string_view_type(&scrutinee) && is_string_view_type(&constant));
            if !compatible {
                self.push_error(
                    pattern.span,
                    "S01",
                    format!("constant pattern `{resolved}` of type `{constant}` cannot match a `{scrutinee}` value"),
                );
            }
        }
    }

    /// D-035: `+` on text gives an owned `String` (`__text_concat`), except
    /// for two compile-time constants, which stay a constant `str`; an
    /// arithmetic operator on a type with an `add`/`sub`/`mul`/`div`/`rem`
    /// method (the `Add`... traits) calls it. Returns the operator's type
    /// when it is lowered to a call.
    fn operator_call(&mut self, span: Span, op: &BinOpKind, left: &ExprEval, right: &ExprEval) -> Option<ExprEval> {
        let (Some(left_ty), Some(right_ty)) = (left.ty.as_ref(), right.ty.as_ref()) else {
            return None;
        };
        // Placeholder expressions are expanded by code generation from the
        // literal, after the rewrite: `str + str` keeps the built-in view
        // concatenation there, and other lowered operators need a binding.
        if self.format_placeholder_depth > 0 {
            let depth = std::mem::take(&mut self.format_placeholder_depth);
            let lowered = self.operator_call(span, op, left, right);
            self.format_placeholder_depth = depth;
            let call = self.operator_calls.pop_if(|(recorded, _)| *recorded == span);
            return match (lowered, call) {
                (Some(_), Some((_, OperatorCall::Function(name)))) if name == "string.__text_concat" => None,
                (Some(eval), Some(_)) => {
                    self.push_error(
                        span,
                        "S06",
                        "this operator calls a function (`String` text or an operator trait); bind its result to a name before the `{...}` placeholder".to_string(),
                    );
                    Some(eval)
                }
                _ => None,
            };
        }
        let left_ty = self.resolve_type_aliases(left_ty);
        let right_ty = self.resolve_type_aliases(right_ty);
        let text = |ty: &TypeKind| {
            if is_string_view_type(ty) {
                Some(false)
            } else if matches!(ty, TypeKind::Named { name, type_args } if name == "String" && type_args.is_empty()) {
                Some(true)
            } else {
                None
            }
        };
        if matches!(op, BinOpKind::Add)
            && let (Some(left_owned), Some(right_owned)) = (text(&left_ty), text(&right_ty))
        {
            if !left_owned && !right_owned && left.const_value.is_some() && right.const_value.is_some() {
                return None;
            }
            let function = match (left_owned, right_owned) {
                (false, false) => "string.__text_concat",
                (true, false) => "string.__string_plus_str",
                (true, true) => "string.__string_plus_string",
                (false, true) => "string.__str_plus_string",
            };
            // Without the prelude (a bare analyzer) the operator keeps its
            // built-in checks.
            self.resolve_symbol(function)?;
            self.operator_calls.push((span, OperatorCall::Function(function.to_string())));
            return Some(ExprEval {
                ty: Some(TypeKind::Named { name: "String".to_string(), type_args: Vec::new() }),
                const_value: None,
            });
        }
        let (trait_name, method) = match op {
            BinOpKind::Add => ("Add", "add"),
            BinOpKind::Sub => ("Sub", "sub"),
            BinOpKind::Mul => ("Mul", "mul"),
            BinOpKind::Div => ("Div", "div"),
            BinOpKind::Mod => ("Rem", "rem"),
            _ => return None,
        };
        let TypeKind::Named { name, type_args } = &left_ty else {
            return None;
        };
        // `a + b` with `a: T` and `T: Add[...]`: the bound's method.
        if type_args.is_empty() && self.current_generic_params.iter().any(|scope| scope.contains(name)) {
            let bounded = self.current_generic_bounds().into_iter().any(|(param, bound)| {
                param == *name && {
                    let (base, _) = self.bound_parts(&bound);
                    base.rsplit('.').next() == Some(trait_name)
                }
            });
            if !bounded {
                return None;
            }
            let ty = self.bounded_generic_method(Some(&left_ty), method, span)??;
            self.operator_calls.push((span, OperatorCall::Method(method.to_string())));
            return Some(ExprEval { ty: Some(ty), const_value: None });
        }
        if name == "String" || !(self.struct_defs.contains_key(name) || self.enums.contains_key(name)) {
            return None;
        }
        // Only an implementation of the operator trait overloads it, not
        // any method that happens to be called `add`.
        let leaf = name.rsplit('.').next().unwrap_or(name);
        let implements = [name.as_str(), leaf].iter().any(|key| {
            self.trait_impls.get(*key).is_some_and(|traits| traits.contains(trait_name))
        });
        if !implements {
            return None;
        }
        let symbol = [format!("{name}.{method}"), format!("{leaf}.{method}")]
            .into_iter()
            .find_map(|candidate| self.resolve_symbol(&candidate))?;
        self.operator_calls.push((span, OperatorCall::Method(method.to_string())));
        Some(ExprEval { ty: symbol.ty, const_value: None })
    }

    pub(super) fn validate_match_pattern(
        &mut self,
        pattern: &Pattern,
        scrutinee_ty: &Option<TypeKind>,
    ) -> (MatchArmInfo, Vec<String>) {
        if let PatternKind::Literal(literal) = &pattern.node {
            let valid = scrutinee_ty.as_ref().is_some_and(|ty| {
                matches!(ty, TypeKind::Error)
                    || match literal {
                        LiteralValue::Int(_) | LiteralValue::Bool(_) => {
                            Self::is_integer(ty) || matches!(ty, TypeKind::Bool)
                        }
                        LiteralValue::Float(_) => Self::is_float(ty),
                        LiteralValue::Str(_) => is_string_view_type(ty),
                    }
            });
            if !valid {
                self.push_error(
                    pattern.span,
                    "S01",
                    "literal pattern is incompatible with the scrutinee type".to_string(),
                );
            }
            // A constant's value was checked as a constant pattern.
            if let (LiteralValue::Int(value @ 0..), Some(ty)) = (literal, scrutinee_ty)
                && let Some((min, max)) = Self::integer_range(ty)
                && *value > max
            {
                self.push_error(
                    pattern.span,
                    "S06",
                    format!("integer literal {value} does not fit in `{ty}` (range {min}..={max}): this pattern never matches"),
                );
            }
        }
        match &pattern.node {
            PatternKind::Wildcard | PatternKind::Literal(_) => (
                MatchArmInfo {
                    span: pattern.span,
                    kind: MatchArmKindInfo::Wildcard,
                    has_guard: false,
                },
                Vec::new(),
            ),
            // A module constant's name tests equality with its value; any
            // other name binds the value.
            PatternKind::Bind(name) if self.resolve_module_const_name(name).is_some() => {
                let resolved = self.resolve_module_const_name(name).expect("checked");
                self.note_const_pattern(pattern, &resolved, scrutinee_ty);
                (
                    MatchArmInfo {
                        span: pattern.span,
                        kind: MatchArmKindInfo::Wildcard,
                        has_guard: false,
                    },
                    Vec::new(),
                )
            }
            PatternKind::Bind(name) | PatternKind::RefBind(name) => (
                MatchArmInfo {
                    span: pattern.span,
                    kind: MatchArmKindInfo::Wildcard,
                    has_guard: false,
                },
                vec![name.clone()],
            ),
            // An upper-case name parses as a variant: it names a constant when
            // the scrutinee has no such variant.
            PatternKind::Variant {
                enum_name: None,
                variant,
                sub_patterns,
            } if sub_patterns.is_empty()
                && !self.scrutinee_has_variant(scrutinee_ty, variant)
                && self.resolve_module_const_name(variant).is_some() =>
            {
                let resolved = self.resolve_module_const_name(variant).expect("checked");
                self.note_const_pattern(pattern, &resolved, scrutinee_ty);
                (
                    MatchArmInfo {
                        span: pattern.span,
                        kind: MatchArmKindInfo::Wildcard,
                        has_guard: false,
                    },
                    Vec::new(),
                )
            }
            // An upper-case name of a local binding shadows a constant or a
            // variant of that name, so it binds (`fn f(A: i32) { match x { A => } }`).
            PatternKind::Variant {
                enum_name: None,
                variant,
                sub_patterns,
            } if sub_patterns.is_empty()
                && !self.scrutinee_has_variant(scrutinee_ty, variant)
                && self.scopes.iter().skip(1).any(|scope| scope.contains_key(variant.as_str())) =>
            {
                self.variant_bindings.push(pattern.span);
                (
                    MatchArmInfo {
                        span: pattern.span,
                        kind: MatchArmKindInfo::Wildcard,
                        has_guard: false,
                    },
                    vec![variant.clone()],
                )
            }
            // `module.CONST` names another module's constant.
            PatternKind::Variant {
                enum_name: Some(module),
                variant,
                sub_patterns,
            } if sub_patterns.is_empty()
                && !self.enums.contains_key(module)
                && self.qualified_const_pattern(module, variant).is_some() =>
            {
                let resolved = self.qualified_const_pattern(module, variant).expect("checked");
                if self.resolve_symbol(&resolved).is_some_and(|symbol| !symbol.public) {
                    self.push_error(
                        pattern.span,
                        "S04",
                        format!("const `{variant}` is private to its module"),
                    );
                }
                self.note_const_pattern(pattern, &resolved, scrutinee_ty);
                (
                    MatchArmInfo {
                        span: pattern.span,
                        kind: MatchArmKindInfo::Wildcard,
                        has_guard: false,
                    },
                    Vec::new(),
                )
            }
            PatternKind::Variant {
                enum_name,
                variant,
                sub_patterns,
            } => {
                if let Some(TypeKind::Named { name, .. }) = scrutinee_ty {
                    let target_enum = enum_name.clone().unwrap_or_else(|| name.clone());

                    if target_enum != *name {
                        self.push_error(
                            pattern.span,
                            "S09",
                            format!(
                                "pattern enum '{}' does not match scrutinee enum '{}'",
                                target_enum, name
                            ),
                        );
                    }

                    if let Some(info) = self.enums.get(&target_enum) {
                        if let Some(expected_arity) = info.variants.get(variant) {
                            if *expected_arity != sub_patterns.len() {
                                self.push_error(
                                    pattern.span,
                                    "S09",
                                    format!(
                                        "variant '{}.{}' expects {} binding(s), got {}",
                                        target_enum,
                                        variant,
                                        expected_arity,
                                        sub_patterns.len()
                                    ),
                                );
                            }
                        } else {
                            self.push_error(
                                pattern.span,
                                "S04",
                                format!(
                                    "unknown variant '{}.{}' in match pattern",
                                    target_enum, variant
                                ),
                            );
                        }
                    } else {
                        self.push_error(
                            pattern.span,
                            "S04",
                            format!("unknown enum '{}' in match pattern", target_enum),
                        );
                    }
                } else if scrutinee_ty.is_some() {
                    self.push_error(
                        pattern.span,
                        "S09",
                        "variant pattern requires enum scrutinee".to_string(),
                    );
                }

                // Lowering consumes this checked discriminant instead of searching
                // unrelated enums with the same variant spelling.
                let target = match scrutinee_ty {
                    Some(TypeKind::Named { name, .. }) => Some(name.as_str()),
                    _ => enum_name.as_deref(),
                };
                let tags: std::collections::BTreeSet<usize> = if let Some(target) = target {
                    self.enums
                        .get(target)
                        .and_then(|info| info.order.iter().position(|name| name == variant))
                        .into_iter()
                        .collect()
                } else {
                    self.enums
                        .values()
                        .filter_map(|info| info.order.iter().position(|name| name == variant))
                        .collect()
                };
                if tags.len() == 1 {
                    self.match_pattern_tags.insert(
                        (pattern.span.start, pattern.span.end),
                        *tags.first().unwrap(),
                    );
                } else if scrutinee_ty.is_none() {
                    self.push_error(pattern.span, "S14", format!("variant `{variant}` has no unique discriminant; annotate the scrutinee enum type"));
                }

                let payloads = self.match_pattern_payload_types(scrutinee_ty.as_ref(), variant);
                let mut payload_coverage = super::PayloadCoverage::Full;
                for (index, sub_pattern) in sub_patterns.iter().enumerate() {
                    if matches!(
                        sub_pattern.node,
                        PatternKind::Wildcard | PatternKind::Bind(_) | PatternKind::RefBind(_)
                    ) {
                        continue;
                    }
                    if let Some(payload) =
                        payloads.as_ref().and_then(|payloads| payloads.get(index))
                    {
                        let payload = self.resolve_type_aliases(payload);
                        let (nested, _) = self.validate_match_pattern(sub_pattern, &Some(payload.clone()));
                        // Struct sub-patterns keep their run-time check; a
                        // literal or a second refutable position is partial.
                        let position_coverage = match (&sub_pattern.node, &payload) {
                            (PatternKind::Variant { .. }, TypeKind::Named { name, .. }) => {
                                Some(super::PayloadCoverage::Nested {
                                    position: index,
                                    enum_name: name.clone(),
                                    arm: Box::new(nested),
                                })
                            }
                            (PatternKind::Struct { .. }, _) => None,
                            _ => Some(super::PayloadCoverage::Refutable),
                        };
                        if let Some(coverage) = position_coverage {
                            payload_coverage = match payload_coverage {
                                super::PayloadCoverage::Full => coverage,
                                _ => super::PayloadCoverage::Refutable,
                            };
                        }
                    } else {
                        self.push_error(sub_pattern.span, "S14", "nested refutable pattern requires a proven enum payload type; annotate the scrutinee".to_string());
                    }
                }

                let bindings = crate::parser::ast::collect_pattern_bindings(sub_patterns);
                (
                    MatchArmInfo {
                        span: pattern.span,
                        kind: MatchArmKindInfo::Variant {
                            enum_name: enum_name.clone(),
                            variant: variant.clone(),
                            payload: payload_coverage,
                        },
                        has_guard: false,
                    },
                    bindings,
                )
            }
            PatternKind::Struct { name, fields, rest } => {
                let canonical = self
                    .type_name_bindings
                    .get(name)
                    .map(|binding| binding.name.clone())
                    .unwrap_or_else(|| name.clone());
                match scrutinee_ty {
                    Some(owner @ TypeKind::Named { name: owner_name, .. })
                        if *owner_name == canonical && self.struct_defs.contains_key(owner_name) =>
                    {
                        if self.repr_c_structs.contains(owner_name) {
                            self.push_error(pattern.span, "S14", format!("destructuring the C-layout struct `{name}` is not supported; read its fields instead"));
                        }
                        let declared: Vec<String> = self.struct_defs[owner_name]
                            .iter()
                            .map(|(field, _)| field.clone())
                            .collect();
                        for (field, sub_pattern) in fields {
                            let Some(field_ty) = self.struct_pattern_field_type(owner, field) else {
                                self.push_error(sub_pattern.span, "S04", format!("struct `{name}` has no field `{field}`"));
                                continue;
                            };
                            if !matches!(sub_pattern.node, PatternKind::Bind(_) | PatternKind::RefBind(_) | PatternKind::Wildcard) {
                                self.validate_match_pattern(sub_pattern, &Some(field_ty));
                            }
                        }
                        if !rest {
                            let missing: Vec<&String> = declared
                                .iter()
                                .filter(|field| !fields.iter().any(|(written, _)| written == *field))
                                .collect();
                            if !missing.is_empty() {
                                self.push_error(pattern.span, "S09", format!(
                                    "struct pattern `{name}` does not mention field(s) {}; list them or add `..`",
                                    missing.iter().map(|field| format!("`{field}`")).collect::<Vec<_>>().join(", ")
                                ));
                            }
                        }
                        // Lowering reads field offsets from the struct type.
                        self.annotated_exprs.push(ExprAnnotation {
                            span: pattern.span,
                            binding_span: None,
                            ty: Some(owner.clone()),
                            const_value: None,
                            reachable: true,
                            resolved_fn: None,
                            resolved_global: None,
                            resolved_binding: None,
                            auto_deref: false,
                            c_abi_function: false,
                            dyn_coercion: None,
                            slice_coercion: None,
                            exclusive_view_lend: false,
            shared_exclusive_read: false,
                            inferred_type_args: Vec::new(),
                        });
                    }
                    Some(other) => {
                        self.push_error(pattern.span, "S09", format!("struct pattern `{name}` does not match the scrutinee type `{other}`"));
                    }
                    None => {
                        self.push_error(pattern.span, "S14", format!("struct pattern `{name}` requires a scrutinee of a known struct type"));
                    }
                }
                let bindings = crate::parser::ast::collect_pattern_bindings(std::slice::from_ref(pattern));
                (
                    MatchArmInfo {
                        span: pattern.span,
                        // Like literal arms, refutable fields are checked at run
                        // time; an unmatched value traps.
                        kind: MatchArmKindInfo::Wildcard,
                        has_guard: false,
                    },
                    bindings,
                )
            }
        }
    }

    /// Binding types of a variant pattern matched against `ty`, through nested
    /// variant and struct patterns (`Some(Status.Code(code))`).
    fn variant_pattern_binding_types(
        &self,
        pattern: &Pattern,
        ty: &TypeKind,
        binding_types: &mut std::collections::HashMap<String, TypeKind>,
    ) {
        let PatternKind::Variant {
            variant,
            sub_patterns,
            ..
        } = &pattern.node
        else {
            return;
        };
        let ty = self.resolve_type_aliases(ty);
        let Some(payloads) = self.match_pattern_payload_types(Some(&ty), variant) else {
            return;
        };
        for (sub, payload) in sub_patterns.iter().zip(payloads) {
            match &sub.node {
                PatternKind::Bind(name) | PatternKind::RefBind(name) => {
                    binding_types.insert(name.clone(), payload);
                }
                PatternKind::Struct { .. } => {
                    let payload = self.resolve_type_aliases(&payload);
                    self.struct_pattern_binding_types(sub, &payload, binding_types);
                }
                PatternKind::Variant { .. } => {
                    self.variant_pattern_binding_types(sub, &payload, binding_types);
                }
                _ => {}
            }
        }
    }

    /// Resolve payload representation from the actual scrutinee, never merely
    /// from a pattern's spelling. Qualified constructors can still be untyped.
    pub(super) fn match_pattern_payload_types(
        &self,
        scrutinee_ty: Option<&TypeKind>,
        variant: &str,
    ) -> Option<Vec<TypeKind>> {
        let TypeKind::Named { name, type_args } = scrutinee_ty? else {
            return None;
        };
        let info = self.enums.get(name)?;
        let Some(fields) = info.variant_fields.get(variant) else {
            // These are already caller actuals. Substituting the builtin's
            // binder again could capture a caller type also named T or E.
            return match (name.as_str(), variant) {
                ("Option", "Some") | ("Result", "Ok") => {
                    type_args.first().map(|ty| vec![ty.node.clone()])
                }
                ("Result", "Err") => type_args.get(1).map(|ty| vec![ty.node.clone()]),
                _ => None,
            };
        };
        let subst: std::collections::HashMap<_, _> = self
            .declared_type_parameters(name)
            .into_iter()
            .flatten()
            .cloned()
            .zip(type_args.iter().map(|ty| ty.node.clone()))
            .collect();
        Some(
            fields
                .iter()
                .map(|ty| substitute_type_kind(ty, &subst))
                .collect(),
        )
    }

    /// A borrowed enum can expose its discriminant, but no payload storage. In
    /// particular, a direct wildcard is safe while bindings, literals, and
    /// nested patterns could observe or materialize a payload.
    /// A variant pattern whose payload patterns only test literals or bind
    /// (`Rect(w, 0)`); payload bindings are copies then.
    fn is_borrowed_enum_read_pattern(pattern: &Pattern) -> bool {
        match &pattern.node {
            // `ref y` binds a reference to the whole borrowed value (D-047).
            PatternKind::RefBind(_) => true,
            PatternKind::Variant { sub_patterns, .. } => sub_patterns.iter().all(|sub_pattern| {
                matches!(
                    sub_pattern.node,
                    PatternKind::Wildcard | PatternKind::Bind(_) | PatternKind::RefBind(_) | PatternKind::Literal(_)
                )
            }),
            _ => false,
        }
    }

    /// A `Copy` value with no storage of its own (copying it duplicates its
    /// words): numbers, `bool`, `str`, shared references, raw pointers.
    fn is_plain_copy_type(&self, ty: &TypeKind) -> bool {
        !matches!(self.resolve_type_aliases(ty), TypeKind::Named { .. }) && self.is_copy_type(ty)
    }

    fn is_borrowed_enum_discriminant_pattern(pattern: &Pattern) -> bool {
        match &pattern.node {
            PatternKind::Wildcard => true,
            PatternKind::Variant { sub_patterns, .. } => sub_patterns
                .iter()
                .all(|sub_pattern| matches!(sub_pattern.node, PatternKind::Wildcard)),
            PatternKind::Bind(_) | PatternKind::RefBind(_) | PatternKind::Literal(_) | PatternKind::Struct { .. } => false,
        }
    }

    /// Report the capture changes of the closure at `span` (D-044, C20ef).
    fn report_capture_changes(&mut self, span: Span, checks: Vec<CaptureCheck>) {
        // A reborrow auto-dereferenced into a `&W!` argument, or passed on
        // as a shared reference to the reference (`h(&r!)` with `x: &RW`),
        // cannot rebind the closure's copy.
        let fires = |analyzer: &Self, changes: &CaptureChanges| {
            changes.definite
                || changes.reborrows.iter().any(|borrow| {
                    !analyzer.shared_reference_arguments.contains(&(borrow.start, borrow.end))
                        && !analyzer
                            .annotated_exprs
                            .iter()
                            .rev()
                            .find(|annotation| annotation.span == *borrow)
                            .is_some_and(|annotation| annotation.auto_deref)
                })
        };
        for check in checks {
            let name = &check.name;
            let in_template = fires(self, &check.unlowered) || fires(self, &check.in_placeholder);
            let message = if check.is_parameter && in_template {
                format!(
                    "closure cannot change captured parameter `{name}` inside a `{{...}}` placeholder: only a `var` can be mutated by a closure, and not in template text (D-044); copy `{name}` into a local `var` and change it outside the template"
                )
            } else if check.is_parameter && (fires(self, &check.direct) || check.body) {
                format!(
                    "closure cannot change captured parameter `{name}`: only a `var` can be mutated by a closure (D-044); copy `{name}` into a local `var` first"
                )
            } else if fires(self, &check.unlowered) {
                format!(
                    "a closure written inside a `{{...}}` placeholder cannot change captured `{name}`; define the closure outside the template (D-044)"
                )
            } else if fires(self, &check.in_placeholder) {
                format!(
                    "closure cannot change captured `{name}` inside a `{{...}}` placeholder; change `{name}` outside the template (D-044)"
                )
            } else if !check.body && fires(self, &check.direct) {
                format!(
                    "closure cannot change captured `{name}` in the header of its own loop: it would change a copy (D-044); change `{name}` outside the closure"
                )
            } else if check.body {
                // D-044: assignments to a captured `var` and `&v!` in the
                // body were lowered by the parser to an implicit `&v!`
                // (parser/captures.rs); what reaches here is a
                // `const`/parameter, or an exclusive method receiver.
                if check.mutable_var {
                    format!(
                        "closure calls a method with an exclusive receiver on captured `{name}`; write `(&{name}!).method(...)` so the closure borrows `{name}` exclusively while it is live (D-044)"
                    )
                } else {
                    format!(
                        "closure cannot mutate captured `{name}`: only a `var` can be mutated by a closure (D-044); declare `{name}` with `var`"
                    )
                }
            } else {
                continue;
            };
            self.push_error(span, "S07", message);
        }
    }

    /// What the place `place` rooted at the capture `name` of type `root`
    /// (`o`, `o.w`, `o.items[i].w`) is: a part of the captured value, of its
    /// type (a reference stored there too: `l.r = rb` replaces it); something
    /// reached through such a reference (`l.r.x`, `*l.r`: a write there
    /// changes the referent); or unknown.
    fn capture_place_type(&self, name: &str, root: &TypeKind, place: &Expr) -> CapturePlace {
        let part = CapturePlace::Owned;
        let through = |owner: CapturePlace| match owner {
            CapturePlace::Owned(TypeKind::Ref { .. } | TypeKind::MutRef { .. }) => Err(CapturePlace::ThroughReference),
            CapturePlace::Owned(owner) => Ok(owner),
            other => Err(other),
        };
        match &place.node {
            ExprKind::Ident(ident) if ident == name => CapturePlace::Owned(root.clone()),
            ExprKind::Group(inner) => self.capture_place_type(name, root, inner),
            // `*(&p!)` is the place `p`.
            ExprKind::Unary { op: UnaryOpKind::Deref, expr: inner }
                if let ExprKind::Unary { op: UnaryOpKind::RefMut, expr: place } = &ungrouped_expr(inner).node =>
            {
                self.capture_place_type(name, root, place)
            }
            // `*p` of a reference reached through the capture is its referent.
            ExprKind::Unary { op: UnaryOpKind::Deref, expr: inner } => match through(self.capture_place_type(name, root, inner)) {
                Err(CapturePlace::ThroughReference) => CapturePlace::ThroughReference,
                _ => CapturePlace::Unknown,
            },
            ExprKind::Field { object, name: field } => match through(self.capture_place_type(name, root, borrowed_object(object))) {
                Ok(owner) => self
                    .struct_pattern_field_type(&owner, field)
                    .map_or(CapturePlace::Unknown, part),
                Err(other) => other,
            },
            ExprKind::Index { object, indices } if indices.len() == 1 => {
                match through(self.capture_place_type(name, root, borrowed_object(object))) {
                    Ok(TypeKind::Array { elem_ty, .. }) => part(self.resolve_type_aliases(&elem_ty.node)),
                    Ok(TypeKind::Named { name: container, type_args }) if container == "Array" && type_args.len() == 1 => {
                        part(self.resolve_type_aliases(&type_args[0].node))
                    }
                    Ok(_) => CapturePlace::Unknown,
                    Err(other) => other,
                }
            }
            _ => CapturePlace::Unknown,
        }
    }

    /// The type of `field` in the struct type `owner`, with the owner's
    /// generic arguments substituted.
    pub(super) fn struct_pattern_field_type(&self, owner: &TypeKind, field: &str) -> Option<TypeKind> {
        let TypeKind::Named { name, type_args } = owner else {
            return None;
        };
        let raw = self
            .struct_defs
            .get(name)?
            .iter()
            .find(|(field_name, _)| field_name == field)
            .map(|(_, ty)| ty.clone())?;
        let parameters = self
            .struct_generic_params
            .get(name)
            .cloned()
            .unwrap_or_default();
        let subst: std::collections::HashMap<String, TypeKind> = parameters
            .iter()
            .zip(type_args.iter())
            .map(|(parameter, argument)| (parameter.clone(), argument.node.clone()))
            .collect();
        Some(self.resolve_type_aliases(&substitute_type_kind(&raw, &subst)))
    }

    /// Binding types of a struct pattern's fields, recursively.
    fn struct_pattern_binding_types(
        &self,
        pattern: &Pattern,
        ty: &TypeKind,
        out: &mut std::collections::HashMap<String, TypeKind>,
    ) {
        match &pattern.node {
            PatternKind::Bind(name) | PatternKind::RefBind(name) => {
                out.insert(name.clone(), ty.clone());
            }
            PatternKind::Struct { fields, .. } => {
                for (field, sub_pattern) in fields {
                    if let Some(field_ty) = self.struct_pattern_field_type(ty, field) {
                        self.struct_pattern_binding_types(sub_pattern, &field_ty, out);
                    }
                }
            }
            _ => {}
        }
    }

    /// Assignment validation must not execute target operands a second time.
    fn assignment_operand_type(&self, expr: &Expr) -> Option<TypeKind> {
        self.latest_annotation(expr.span)
            .and_then(|annotation| annotation.ty.clone())
    }

    /// The binding whose own storage a field place `a.b.c` lies in: reached
    /// through field accesses, elements of arrays (`a[i].c`, plan C20io) and
    /// grouping only, never through a value of reference or pointer type (a
    /// write there goes through the pointer).
    fn field_place_root<'e>(&self, expr: &'e Expr) -> Option<&'e str> {
        if self.assignment_operand_type(expr).is_some_and(|ty| {
            matches!(
                self.resolve_type_aliases(&ty),
                TypeKind::Ref { .. } | TypeKind::MutRef { .. } | TypeKind::RawPtr { .. }
            )
        }) {
            return None;
        }
        match &expr.node {
            ExprKind::Ident(name) => Some(name.as_str()),
            ExprKind::Group(inner) | ExprKind::Cast { expr: inner, .. } => self.field_place_root(inner),
            ExprKind::Field { object, .. } => self.field_place_root(object),
            ExprKind::Index { object, .. } if self.has_assignable_elements(object) => self.field_place_root(object),
            _ => None,
        }
    }

    /// Whether `object[i]` is a place in `object`: a fixed array or an
    /// `Array`. A user `Index` returns a value of its own.
    fn has_assignable_elements(&self, object: &Expr) -> bool {
        self.assignment_operand_type(object).is_some_and(|ty| match self.resolve_type_aliases(&ty) {
            TypeKind::Array { .. } => true,
            TypeKind::Named { name, .. } => name == "Array",
            _ => false,
        })
    }

    /// S07 for an assignment to a `part` of `object` when that lies in a
    /// `const` binding, as `&T!` method calls on it already are, or in the
    /// value of a `match`, whose arm may yield a `const` or borrowed binding
    /// (plan C20io). Paths through a dereference (`(*p).f`) are checked by
    /// their pointer instead.
    fn reject_immutable_place(&mut self, target: &Expr, object: &Expr, part: &str) {
        if let Some(root) = self.field_place_root(object)
            && let Some(symbol) = self.resolve_symbol(root)
            && matches!(symbol.kind, SymbolKind::Variable { mutable: false })
        {
            self.push_error(target.span, "S07", format!("cannot assign to {part} of const '{root}'"));
        }
        if self.is_field_of_match(object) {
            self.push_error(
                target.span,
                "S07",
                format!(
                    "cannot assign to {part} of a `match` or `if` value; assign inside its arms, or bind the value to a `var` first"
                ),
            );
        }
    }

    /// Whether the field place `object` lies in the value of a `match` (an
    /// `if` value is one), not behind a reference it yields.
    fn is_field_of_match(&self, object: &Expr) -> bool {
        let behind_reference = self.assignment_operand_type(object).is_some_and(|ty| {
            matches!(
                self.resolve_type_aliases(&ty),
                TypeKind::Ref { .. } | TypeKind::MutRef { .. } | TypeKind::RawPtr { .. }
            )
        });
        !behind_reference
            && match &object.node {
                ExprKind::Group(inner)
                | ExprKind::Cast { expr: inner, .. }
                | ExprKind::Field { object: inner, .. }
                | ExprKind::Index { object: inner, .. } => self.is_field_of_match(inner),
                ExprKind::Match { .. } => true,
                _ => false,
            }
    }

    pub(super) fn analyze_assign_target(&mut self, target: &Expr) {
        if self.lvalue_contains_shared_deref(target) {
            self.push_error(
                target.span,
                "S07",
                "cannot assign through a shared reference".to_string(),
            );
            return;
        }
        if let Some(pointer) = self.lvalue_read_only_pointer(target) {
            self.push_error(
                target.span,
                "S07",
                format!(
                    "cannot write through `{pointer}`, a read-only raw pointer; use `*T!` (declare it writable or cast with `as *T!`)"
                ),
            );
            return;
        }
        // Strip grouping parentheses so e.g. `(arr[0]) += 1` and `(*p)++` are valid lvalues.
        let mut target = target;
        while let ExprKind::Group(inner) = &target.node {
            target = inner;
        }
        if let ExprKind::Unary { op: UnaryOpKind::Deref, expr: inner } = &target.node
            && (self.is_variadic_buffer_reference(inner)
                || self.assignment_operand_type(inner).is_some_and(|ty| {
                    matches!(
                        self.resolve_type_aliases(&ty),
                        TypeKind::MutRef { inner }
                            if matches!(self.resolve_type_aliases(&inner.node), TypeKind::Slice { .. })
                    )
                }))
        {
            self.push_error(
                target.span,
                "S07",
                "cannot overwrite a slice through `&[T]!`; rebind a local slice variable directly or write elements of a variadic buffer (`r[i] = ...`)".to_string(),
            );
            return;
        }
        match &target.node {
            ExprKind::Ident(name) if self.resolve_bare_foreign_global_name(name).is_some() => {
                let resolved = self
                    .resolve_bare_foreign_global_name(name)
                    .expect("foreign global resolution changed");
                if self.unsafe_depth == 0 {
                    self.push_error(
                        target.span,
                        "S11",
                        format!("writing foreign global `{name}` requires unsafe context"),
                    );
                }
                let ty = self
                    .resolve_symbol(&resolved)
                    .and_then(|symbol| symbol.ty)
                    .map(|ty| ExprEval {
                        ty: Some(ty),
                        const_value: None,
                    })
                    .unwrap_or_default();
                self.annotate_foreign_global_expr(target, &ty, true, resolved);
            }
            ExprKind::Ident(name) => match self.resolve_symbol(name) {
                None => {
                    self.push_error(target.span, "S04", format!("unknown identifier '{}'", name))
                }
                Some(sym) => match sym.kind {
                    SymbolKind::Parameter if sym.variadic => {
                        self.push_error(
                            target.span,
                            "S07",
                            format!("cannot overwrite variadic parameter `{name}`"),
                        );
                    }
                    SymbolKind::Variable { mutable: false } => {
                        self.push_error(
                            target.span,
                            "S07",
                            format!("cannot assign to const '{}'", name),
                        );
                    }
                    SymbolKind::Function | SymbolKind::TypeName => {
                        self.push_error(target.span, "S07", format!("cannot assign to '{}'", name));
                    }
                    // A `var` or parameter reference may be rebound (D-038,
                    // plan item 37): the borrow checker replaces what it
                    // borrows. Its new value has the shape a reference
                    // initializer needs.
                    SymbolKind::Parameter | SymbolKind::Variable { mutable: true } => {}
                },
            },
            ExprKind::Field { object, name } => {
                let object_ty = self.assignment_operand_type(object);
                self.reject_immutable_place(target, object, "a field");
                // A `const` field is immutable after construction, also
                // through `&T!` and in the type's own methods.
                let aggregate_ty = object_ty.as_ref().map(|ty| match self.resolve_type_aliases(ty) {
                    TypeKind::Ref { inner } | TypeKind::MutRef { inner } => {
                        self.resolve_type_aliases(&inner.node)
                    }
                    other => other,
                });
                if let Some(aggregate_ty) = &aggregate_ty {
                    let type_name = super::declare::type_kind_base_name(aggregate_ty);
                    if self
                        .struct_const_fields
                        .get(&type_name)
                        .is_some_and(|fields| fields.contains(name))
                    {
                        self.push_error(
                            target.span,
                            "S07",
                            format!("cannot assign to const field `{name}`"),
                        );
                    }
                }
                if let Some(TypeKind::Named {
                    name: aggregate_name,
                    ..
                }) = object_ty
                    && self.repr_c_unions.contains(&aggregate_name)
                    && self.unsafe_depth == 0
                {
                    self.push_error(
                        target.span,
                        "S11",
                        format!("writing union field `{name}` requires unsafe context"),
                    );
                }
            }
            ExprKind::Unary {
                op: UnaryOpKind::Deref,
                expr: inner,
            } => {
                // `*m = 3` of `m: M` with `type M = &i64!` (plan C20ki).
                let inner_ty = self.assignment_operand_type(inner).map(|ty| self.resolve_type_aliases(&ty));
                match &inner_ty {
                    Some(TypeKind::RawPtr { .. }) => {
                        if self.unsafe_depth == 0 {
                            self.push_error(
                                target.span,
                                "S11",
                                "store through raw pointer requires unsafe block".to_string(),
                            );
                        }
                    }
                    Some(TypeKind::Ref { .. }) => self.push_error(
                        target.span,
                        "S07",
                        "cannot assign through a shared reference".to_string(),
                    ),
                    Some(TypeKind::MutRef { .. }) => {}
                    None => {}
                    Some(other) => {
                        self.push_error(
                            target.span,
                            "S11",
                            format!("cannot assign through non-pointer type {}", other),
                        );
                    }
                }
            }
            ExprKind::Index { object, indices } => {
                let object_ty = self.assignment_operand_type(object);
                self.require_exclusive_receiver(object, object_ty.as_ref(), "set");
                // An `Array` element is written by `Array.set`, whose receiver
                // is checked above; a fixed array has no method to check.
                if object_ty
                    .as_ref()
                    .is_some_and(|ty| matches!(self.resolve_type_aliases(ty), TypeKind::Array { .. }))
                {
                    self.reject_immutable_place(target, object, "an element");
                }
                let object_value_ty = object_ty
                    .as_ref()
                    .map(|ty| self.resolve_type_aliases(ty))
                    .map(|ty| match ty {
                        TypeKind::Ref { inner } | TypeKind::MutRef { inner } => {
                            self.resolve_type_aliases(&inner.node)
                        }
                        other => other,
                    });
                if matches!(object_value_ty, Some(TypeKind::Ref { .. } | TypeKind::MutRef { .. })) {
                    self.push_error(
                        object.span,
                        "S04",
                        "`[]` through a reference to a reference is not supported; dereference it first (`(*r)[i]`)".to_string(),
                    );
                    return;
                }
                if matches!(&object_value_ty, Some(TypeKind::Bytes)) {
                    self.push_error(target.span, "S07", "byte strings are immutable".to_string());
                }
                // `s[0] = r` of a `str` has no lowering (C20fk review 3); a
                // `[]` through two references is S04 where it is read.
                let mut innermost = object_value_ty.clone();
                while let Some(TypeKind::Ref { inner } | TypeKind::MutRef { inner }) = &innermost {
                    innermost = Some(self.resolve_type_aliases(&inner.node));
                }
                if matches!(innermost, Some(TypeKind::Str)) {
                    self.push_error(
                        target.span,
                        "S07",
                        "cannot assign to an element of a `str`: text views are immutable".to_string(),
                    );
                }
                // An overloaded `index` only reads (plan C20du): there is no
                // assignable element behind `e[k]` of a user type, whatever
                // methods it has (a `set` method is not an indexed setter).
                if let Some(TypeKind::Named { name, .. } | TypeKind::Dyn { trait_name: name, .. }) = &object_value_ty
                    && name != "Array"
                {
                    self.push_error(
                        target.span,
                        "S07",
                        format!(
                            "cannot assign to an element of `{name}`: its `Index` implementation only reads; indexed assignment supports fixed arrays, slices and `Array`"
                        ),
                    );
                }
                if let Some(TypeKind::Named { name, type_args }) = &object_value_ty
                    && name == "Array"
                {
                    let setter_name = format!("{name}.set");
                    if self
                        .resolve_symbol(&setter_name)
                        .is_some_and(|symbol| symbol.unsafe_fn)
                        && self.unsafe_depth == 0
                    {
                        self.push_error(
                            target.span,
                            "S11",
                            "indexed assignment requires unsafe context while its setter is unsafe"
                                .to_string(),
                        );
                    }
                    let from = self
                        .current_function
                        .last()
                        .cloned()
                        .unwrap_or_else(|| "__program__".to_string());
                    let type_kinds: Vec<TypeKind> =
                        type_args.iter().map(|arg| arg.node.clone()).collect();
                    if type_kinds.is_empty() {
                        self.add_dependency_edge(DependencyKind::Call, &from, "Array.set");
                    } else {
                        // Record the real `Array.set` signature with the
                        // receiver's generics substituted, not only the
                        // element type, so the layout record is complete.
                        let set_signature = self.resolve_symbol("Array.set").map(|symbol| {
                            (symbol.params.clone(), symbol.ty.clone(), symbol.variadic)
                        });
                        let array_generic_params = self
                            .struct_generic_params
                            .get("Array")
                            .cloned()
                            .unwrap_or_default();
                        if let Some((params, return_ty, variadic)) = set_signature {
                            let substitution: std::collections::HashMap<String, TypeKind> =
                                array_generic_params
                                    .iter()
                                    .cloned()
                                    .zip(type_kinds.iter().cloned())
                                    .collect();
                            let substituted_params: Vec<TypeKind> = params
                                .iter()
                                .map(|param| substitute_type_kind(param, &substitution))
                                .collect();
                            let substituted_return =
                                return_ty.map(|ty| substitute_type_kind(&ty, &substitution));
                            self.record_fn_value_layout(
                                "Array.set",
                                &type_kinds,
                                &substituted_params,
                                substituted_return.as_ref(),
                                variadic,
                                target.span,
                            );
                        } else {
                            self.record_fn_value_layout(
                                "Array.set",
                                &type_kinds,
                                &type_kinds,
                                None,
                                false,
                                target.span,
                            );
                        }
                        let mangled = mangle_monomorphized("Array.set", &type_kinds);
                        if !self.has_monomorphization("Array.set", &type_kinds, &mangled) {
                            self.monomorphizations.push(MonomorphizationInfo {
                                fn_name: "Array.set".to_string(),
                                type_args: type_kinds,
                                mangled_name: mangled.clone(),
                            });
                        }
                        self.add_dependency_edge(DependencyKind::Call, &from, &mangled);
                    }
                }
                let _ = indices;
            }
            _ => {
                self.push_error(target.span, "S07", "invalid assignment target".to_string());
            }
        }
    }

    /// The read-only raw pointer type (`*T`) a place writes through, if any:
    /// `*p = v`, `(*p).field = v`, `(*p)[i] = v`.
    fn lvalue_read_only_pointer(&self, target: &Expr) -> Option<TypeKind> {
        match &target.node {
            ExprKind::Group(inner) => self.lvalue_read_only_pointer(inner),
            ExprKind::Field { object, .. } | ExprKind::Index { object, .. } => self
                .assignment_operand_type(object)
                .map(|ty| self.resolve_type_aliases(&ty))
                .filter(|ty| matches!(ty, TypeKind::RawPtr { exclusive: false, .. }))
                .or_else(|| self.lvalue_read_only_pointer(object)),
            ExprKind::Unary {
                op: UnaryOpKind::Deref,
                expr: inner,
            } => self
                .assignment_operand_type(inner)
                .map(|ty| self.resolve_type_aliases(&ty))
                .filter(|ty| matches!(ty, TypeKind::RawPtr { exclusive: false, .. })),
            _ => None,
        }
    }

    /// Why the reference `argument` cannot stand in for its referent under
    /// `bound` (see `check_bound`), if it cannot.
    fn reference_argument_mismatch(&self, argument: &TypeKind, bound: &str) -> Option<String> {
        // The reference levels down to the referent; a `&Self!` method needs
        // every level exclusive.
        let mut levels = 0;
        let mut exclusive = true;
        let mut referent = argument.clone();
        while let TypeKind::Ref { inner } | TypeKind::MutRef { inner } = &referent {
            levels += 1;
            exclusive &= matches!(referent, TypeKind::MutRef { .. });
            referent = self.resolve_type_aliases(&inner.node);
        }
        // A raw pointer below the references implements no trait either
        // (plan C20hb: `f(&p)` of `p: *W` called `W.get` with the pointer's
        // slot).
        if matches!(referent, TypeKind::RawPtr { .. }) {
            return Some("it reaches a raw pointer, which implements no trait".to_string());
        }
        // A shared `&str` is the view itself (D-030); a further level of a
        // `str` is not loaded for its methods (plan C20gw).
        let view = matches!(referent, TypeKind::Str);
        if view && !(levels == 1 && !exclusive) {
            return Some("a reference to a `str` view is not supported there; pass the view (`*r`)".to_string());
        }
        let methods = self.bound_trait_signatures(bound)?;
        let mut names: Vec<&String> = methods.keys().collect();
        names.sort();
        for name in names {
            let signature = &methods[name];
            let receiver = signature
                .has_explicit_receiver
                .then(|| signature.params.first().map(|ty| self.resolve_type_aliases(ty)))
                .flatten();
            let rest = if signature.has_explicit_receiver { 1 } else { 0 };
            match receiver {
                Some(TypeKind::MutRef { .. }) if !exclusive => {
                    return Some(format!("`{name}` takes `self: &Self!`, which a shared reference cannot lend"));
                }
                Some(TypeKind::Ref { .. } | TypeKind::MutRef { .. }) => {}
                // The view is the value; a scalar is loaded through one level.
                Some(_) if view || (levels == 1 && is_scalar_copy_type(&referent)) => {}
                None if signature.associated => {}
                _ => return Some(format!("`{name}` does not borrow `self`")),
            }
            if !view
                && signature.params.iter().skip(rest).chain(std::iter::once(&signature.return_ty)).any(type_mentions_self)
            {
                return Some(format!("`{name}` names `Self` beyond its receiver"));
            }
        }
        None
    }

    /// Whether a value of `ty`, auto-dereferenced for a field or element,
    /// passes a shared reference (through aliases and `&U!` levels), or is
    /// a slice itself. A slice reached through `&xs!` is written through
    /// that exclusive reference (`reference[0]++` of a variadic tail).
    fn reference_chain_has_shared_level(&self, ty: &TypeKind) -> bool {
        let mut ty = self.resolve_type_aliases(ty);
        loop {
            match ty {
                TypeKind::Ref { .. } | TypeKind::Slice { .. } => return true,
                TypeKind::MutRef { inner } => ty = self.resolve_type_aliases(&inner.node),
                _ => return false,
            }
        }
    }

    /// Whether `object` (the object of a field or element place) reaches
    /// storage it may not write: a shared level of its chain. A slice's
    /// elements belong to its lender even behind `&xs!` (plan C20gz: `var r
    /// = &xs!; r[0] = 9` of `f(&a)` changed a `const` array); only a local
    /// bound from `&items!` of the call's own variadic tail writes them.
    fn object_reaches_shared_storage(&self, object: &Expr) -> bool {
        self.assignment_operand_type(object).is_some_and(|ty| self.reference_chain_has_shared_level(&ty))
            && !self.is_variadic_buffer_reference(object)
    }

    /// Whether `expr` is `&items!` of a variadic parameter directly.
    fn is_variadic_parameter_mut_ref(&self, expr: &Expr) -> bool {
        matches!(
            &strip_expr_groups(expr).node,
            ExprKind::Unary { op: UnaryOpKind::RefMut, expr: place }
                if matches!(&strip_expr_groups(place).node, ExprKind::Ident(root)
                    if self
                        .resolve_symbol(root)
                        .is_some_and(|symbol| matches!(symbol.kind, SymbolKind::Parameter) && symbol.variadic))
        )
    }

    /// A local bound directly from `&items!` of a variadic parameter, or
    /// `&items!` itself.
    fn is_variadic_buffer_reference(&self, object: &Expr) -> bool {
        self.is_variadic_parameter_mut_ref(object)
            || matches!(&strip_expr_groups(object).node, ExprKind::Ident(name)
                if self.resolve_symbol(name).is_some_and(|symbol| {
                    symbol.attributes.iter().any(|attribute| attribute == VARIADIC_BUFFER_REFERENCE)
                }))
    }

    /// The attributes of a local bound to `value`: `&items!` of a variadic
    /// parameter (or another local bound from it) marks it as writing the
    /// call's own buffer.
    fn local_attributes(&self, attributes: &[crate::parser::ast::Attribute], value: Option<&Expr>) -> Vec<String> {
        let mut names = extract_attribute_names(attributes);
        if value.is_some_and(|value| self.is_variadic_buffer_reference(value)) {
            names.push(VARIADIC_BUFFER_REFERENCE.to_string());
        }
        names
    }

    fn lvalue_contains_shared_deref(&self, target: &Expr) -> bool {
        match &target.node {
            ExprKind::Group(inner) => self.lvalue_contains_shared_deref(inner),
            // A `[T]` slice is a shared view of its elements (a lent `&a`,
            // a `view`, a variadic buffer): writing through it would change
            // storage only shared-borrowed (plan C26: `xs[0] = 5` changed a
            // `const` array lent as `&a`).
            // Any shared level of an auto-dereferenced chain counts (plan
            // C20eu: `r.x = 77` of `r: &RW!` with `type RW = &W`).
            ExprKind::Field { object, .. } | ExprKind::Index { object, .. } => {
                self.object_reaches_shared_storage(object) || self.lvalue_contains_shared_deref(object)
            }
            ExprKind::Unary {
                op: UnaryOpKind::Deref,
                expr: inner,
            } => matches!(
                self.assignment_operand_type(inner),
                Some(TypeKind::Ref { .. })
            ),
            _ => false,
        }
    }

    /// `&str` is the view itself while `&str!` points at a `str` slot
    /// (D-030), and a reference to a reference has its own layout: such a
    /// `&U!` keeps its type behind a shared reference. Replacing the view or
    /// reference in the slot invalidates no copy of it, and a deeper `&T!`
    /// reached through it is still shared (`**p`).
    fn is_str_pointee(&self, ty: &TypeKind) -> bool {
        matches!(
            self.resolve_type_aliases(ty),
            TypeKind::Str | TypeKind::Ref { .. } | TypeKind::MutRef { .. }
        )
    }

    /// Whether the place `expr` (`m.inner`, `a[0].w`, `(*r).x`) lies behind
    /// a shared reference: some object on its path is a `&T`.
    fn place_reached_through_shared_reference(&self, expr: &Expr) -> bool {
        match &expr.node {
            ExprKind::Group(inner) => self.place_reached_through_shared_reference(inner),
            ExprKind::Field { object, .. } | ExprKind::Index { object, .. } => {
                self.object_reaches_shared_storage(object) || self.place_reached_through_shared_reference(object)
            }
            ExprKind::Unary { op: UnaryOpKind::Deref, expr: inner } => {
                matches!(
                    self.assignment_operand_type(inner).map(|ty| self.resolve_type_aliases(&ty)),
                    Some(TypeKind::Ref { .. })
                ) || self.place_reached_through_shared_reference(inner)
            }
            _ => false,
        }
    }

    /// Whether a method with a borrowing receiver can be called on `object`,
    /// a place reached through `*r`: `(*r).get()`, `(*q)[i].get()` and
    /// `(*r).p.get()` borrow what `r` points to and copy nothing, also when
    /// it is `Copy`. The program is analyzed again with `r.get()`, which
    /// decides on the exclusive access. A reference copied out of another
    /// one (`(*rr).get()` of `rr: &&T`) is an ordinary shared receiver.
    fn receiver_reaches_through_references(&mut self, object: &Expr, shared: bool, exclusive: bool) -> bool {
        if !shared && !exclusive {
            return false;
        }
        let mut place = object;
        loop {
            match &place.node {
                ExprKind::Group(inner) => place = inner,
                ExprKind::Field { object, .. } | ExprKind::Index { object, .. } => place = object,
                ExprKind::Unary { op: UnaryOpKind::Deref, expr: reference } => {
                    let operand = self
                        .annotated_exprs
                        .iter()
                        .rev()
                        .find(|annotation| {
                            annotation.span.start == reference.span.start && annotation.span.end == reference.span.end
                        })
                        .and_then(|annotation| annotation.ty.as_ref())
                        .map(|ty| self.resolve_type_aliases(ty));
                    let Some(TypeKind::Ref { inner } | TypeKind::MutRef { inner }) = operand else {
                        return false;
                    };
                    let referent = self.resolve_type_aliases(&inner.node);
                    if matches!(referent, TypeKind::Ref { .. } | TypeKind::MutRef { .. }) {
                        return shared;
                    }
                    self.accessed_referents.insert((place.span.start, place.span.end));
                    return self.names_referent_place(place.span, &referent);
                }
                _ => return false,
            }
        }
    }

    fn expr_dereferences_shared_reference(&self, expr: &Expr) -> bool {
        match &expr.node {
            ExprKind::Group(inner) => self.expr_dereferences_shared_reference(inner),
            ExprKind::Field { object, .. } | ExprKind::Index { object, .. } => {
                self.expr_dereferences_shared_reference(object)
            }
            ExprKind::Unary {
                op: UnaryOpKind::Deref,
                expr: inner,
            } => self
                .annotated_exprs
                .iter()
                .rev()
                .find(|annotation| {
                    annotation.span.start == inner.span.start
                        && annotation.span.end == inner.span.end
                })
                .and_then(|annotation| annotation.ty.as_ref())
                .is_some_and(|ty| contains_non_string_reference(&self.resolve_type_aliases(ty))),
            _ => false,
        }
    }

    /// A concrete value where a type parameter is expected, or a type
    /// parameter's value where a concrete type is expected (`fn f[T](v:
    /// i64, h: T) T { ret v; }` fabricated a pointer from an integer for
    /// `T = &i32`, 2026-12-09). Operators stay template-checked.
    pub(super) fn concrete_value_as_type_parameter(&self, expected: &TypeKind, actual: &TypeKind) -> bool {
        let is_param = |ty: &TypeKind| {
            matches!(ty, TypeKind::Named { name, type_args } if type_args.is_empty()
                && self.current_generic_params.iter().any(|params| params.contains(name)))
        };
        let expected = self.resolve_type_aliases(expected);
        let actual = self.resolve_type_aliases(actual);
        let concrete = |ty: &TypeKind| !is_param(ty) && !matches!(ty, TypeKind::Error | TypeKind::Never);
        match (is_param(&expected), is_param(&actual)) {
            (true, false) => concrete(&actual),
            // A bounded `T` converts to a trait object (`const o: dyn Show =
            // item;` with `T: Show`), checked by the bound.
            (false, true) => concrete(&expected) && !matches!(expected, TypeKind::Void | TypeKind::Dyn { .. }),
            _ => false,
        }
    }

    pub(super) fn types_compatible(&self, a: &TypeKind, b: &TypeKind) -> bool {
        let a = self.resolve_type_aliases(a);
        let b = self.resolve_type_aliases(b);
        match (&a, &b) {
            (TypeKind::Error, _) | (_, TypeKind::Error) => true,
            // Never (!) is compatible with any type — diverging arms unify with anything
            (TypeKind::Never, _) | (_, TypeKind::Never) => true,
            // A concrete type converts to `dyn Trait` when an impl of the
            // trait targets its type arguments: specific check before the
            // broad Named fallback.
            (TypeKind::Dyn { trait_name }, TypeKind::Named { name, .. }) => {
                self.trait_impls
                    .get(name.as_str())
                    .is_some_and(|ts| ts.contains(trait_name.as_str()))
                    && self.impl_target_matches(trait_name, &b)
            }
            // A trait object never converts back to a concrete type (C20fc:
            // `[K { .. }, x]` of `x: dyn Val` read the trait object as a `K`).
            (TypeKind::Named { .. }, TypeKind::Dyn { .. }) => false,
            (
                TypeKind::Named {
                    name: a_name,
                    type_args: a_args,
                },
                TypeKind::Named {
                    name: b_name,
                    type_args: b_args,
                },
            ) => {
                a_name == b_name
                    && ((a_args.is_empty() && b_args.is_empty())
                        || (a_args.len() == b_args.len()
                            && a_args
                                .iter()
                                .zip(b_args.iter())
                                .all(|(a, b)| self.generic_type_args_compatible(&a.node, &b.node))))
            }
            // Template operators (`p + n` with `p: T`) are checked per
            // instantiation; returns and bindings use
            // `concrete_value_as_type_parameter` (2026-12-09).
            (TypeKind::Named { name, type_args }, _) | (_, TypeKind::Named { name, type_args })
                if type_args.is_empty()
                    && self
                        .current_generic_params
                        .iter()
                        .rev()
                        .any(|params| params.contains(name)) =>
            {
                true
            }
            (a, b) if Self::is_integer(a) && Self::is_integer(b) => true,
            (a, b) if Self::is_float(a) && Self::is_float(b) => true,
            // Integer literal passed where float expected (e.g. show[f64](2)) — implicit widening.
            (a, b) if Self::is_float(a) && Self::is_integer(b) => true,
            (
                TypeKind::Array {
                    elem_ty: a_e,
                    len: a_l,
                },
                TypeKind::Array {
                    elem_ty: b_e,
                    len: b_l,
                },
            ) => a_l == b_l && self.types_compatible(&a_e.node, &b_e.node),
            (TypeKind::Slice { elem_ty: a_e }, TypeKind::Slice { elem_ty: b_e }) => {
                self.types_compatible(&a_e.node, &b_e.node)
            }
            // Array ↔ Slice coercion is not yet implemented at codegen time; passing a
            // fixed-size array where a slice is expected (or vice versa) currently
            // produces incorrect code. Reject it explicitly until the backend supports
            // fat-pointer slice values.
            (TypeKind::Array { elem_ty, .. }, TypeKind::Slice { elem_ty: s_e })
            | (TypeKind::Slice { elem_ty: s_e }, TypeKind::Array { elem_ty, .. }) => {
                let _ = (elem_ty, s_e);
                false
            }
            // An exclusive reference lends as a shared one at the top; what
            // it points to keeps its references exactly (C20ev): `&F!` of a
            // `fn(&String) usize` slot must not receive a `fn(&String!)`,
            // and `&Channel[F]` is written through the shared reference.
            (TypeKind::Ref { inner: a }, TypeKind::Ref { inner: b })
            | (TypeKind::MutRef { inner: a }, TypeKind::MutRef { inner: b }) => {
                self.types_have_same_exact_runtime_shape(&a.node, &b.node)
            }
            // Without an expression to load the view out of (an element, a
            // payload), `&X!` stands for `&X` only where both are pointers
            // (C20ey: `[&str!; 1]` for `[&str; 1]` would read the pointer as
            // a view).
            (TypeKind::Ref { inner: a }, TypeKind::MutRef { inner: b }) => {
                self.types_have_same_exact_runtime_shape(&a.node, &b.node)
                    && !self.pointee_may_be_str_view(&b.node)
            }
            // Raw pointers convert between pointee types (C `void*`
            // semantics); a writable `*T!` is accepted where `*T` is
            // expected, never the reverse. Dereference requires unsafe {}.
            (
                TypeKind::RawPtr { exclusive: expected, .. },
                TypeKind::RawPtr { exclusive: actual, .. },
            ) => !*expected || *actual,
            // Only the literal 0 is a pointer (the null constant, accepted by
            // `check_expr_compat` and comparisons). Integers and pointers do
            // not convert: pointer provenance stays analyzable, and a safe
            // `take(n)` must not build a callback `n as CB` would need
            // `unsafe` for (C20ff).
            (a, TypeKind::CFn { .. }) | (TypeKind::CFn { .. }, a) if Self::is_integer(a) => false,
            (TypeKind::RawPtr { .. }, TypeKind::Ref { .. } | TypeKind::MutRef { .. })
            | (TypeKind::Ref { .. } | TypeKind::MutRef { .. }, TypeKind::RawPtr { .. }) => false,
            // str and &str are interchangeable — both are UTF-8 string views
            (TypeKind::Str, TypeKind::Ref { inner }) | (TypeKind::Ref { inner }, TypeKind::Str)
                if matches!(inner.node, TypeKind::Str) =>
            {
                true
            }
            (
                TypeKind::Fn {
                    params: a_params,
                    return_ty: a_ret,
                },
                TypeKind::Fn {
                    params: b_params,
                    return_ty: b_ret,
                },
            ) => {
                // A function value keeps every reference of its signature
                // (C20ev): `clear(s: &String!)` as `fn(&String) usize` would
                // be called with shared references it writes through.
                a_params.len() == b_params.len()
                    && a_params
                        .iter()
                        .zip(b_params.iter())
                        .all(|(ap, bp)| self.types_have_same_exact_runtime_shape(&ap.node, &bp.node))
                    && self.result_lends_as(&a_ret.node, &b_ret.node)
            }
            (
                TypeKind::CFn {
                    params: a_params,
                    return_ty: a_ret,
                },
                TypeKind::CFn {
                    params: b_params,
                    return_ty: b_ret,
                },
            ) => {
                // A function value keeps every reference of its signature
                // (C20ev): `clear(s: &String!)` as `fn(&String) usize` would
                // be called with shared references it writes through.
                a_params.len() == b_params.len()
                    && a_params
                        .iter()
                        .zip(b_params.iter())
                        .all(|(ap, bp)| self.types_have_same_exact_runtime_shape(&ap.node, &bp.node))
                    && self.types_have_same_exact_runtime_shape(&a_ret.node, &b_ret.node)
            }
            // dyn A ↔ dyn A
            (TypeKind::Dyn { trait_name: a }, TypeKind::Dyn { trait_name: b }) => a == b,
            _ => std::mem::discriminant(&a) == std::mem::discriminant(&b),
        }
    }

    fn generic_type_args_compatible(&self, a: &TypeKind, b: &TypeKind) -> bool {
        let a = self.resolve_type_aliases(a);
        let b = self.resolve_type_aliases(b);
        if matches!(a, TypeKind::Error) || matches!(b, TypeKind::Error) {
            return true;
        }
        let is_scoped_generic = |ty: &TypeKind| {
            matches!(
                ty,
                TypeKind::Named { name, type_args }
                    if type_args.is_empty()
                        && self
                            .current_generic_params
                            .iter()
                            .rev()
                            .any(|params| params.contains(name))
            )
        };
        if is_scoped_generic(&a) || is_scoped_generic(&b) {
            return true;
        }
        match (&a, &b) {
            (
                TypeKind::Named {
                    name: a_name,
                    type_args: a_args,
                },
                TypeKind::Named {
                    name: b_name,
                    type_args: b_args,
                },
            ) => {
                a_name == b_name
                    && a_args.len() == b_args.len()
                    && a_args
                        .iter()
                        .zip(b_args)
                        .all(|(a, b)| self.generic_type_args_compatible(&a.node, &b.node))
            }
            (TypeKind::Ref { inner: a }, TypeKind::Ref { inner: b })
            | (TypeKind::MutRef { inner: a }, TypeKind::MutRef { inner: b })
            | (TypeKind::Slice { elem_ty: a }, TypeKind::Slice { elem_ty: b })
            | (TypeKind::FlexibleArray { elem_ty: a }, TypeKind::FlexibleArray { elem_ty: b }) => {
                self.generic_type_args_compatible(&a.node, &b.node)
            }
            (
                TypeKind::RawPtr { inner: a, exclusive: a_exclusive },
                TypeKind::RawPtr { inner: b, exclusive: b_exclusive },
            ) => a_exclusive == b_exclusive && self.generic_type_args_compatible(&a.node, &b.node),
            (
                TypeKind::Array {
                    elem_ty: a,
                    len: a_len,
                },
                TypeKind::Array {
                    elem_ty: b,
                    len: b_len,
                },
            ) => a_len == b_len && self.generic_type_args_compatible(&a.node, &b.node),
            // A C function pointer is not an owning `fn` value (C20fa):
            // `Option[CB]` for `Option[fn(i64) i64]` would call it as a
            // closure environment.
            (
                TypeKind::Fn {
                    params: a_params,
                    return_ty: a_ret,
                },
                TypeKind::Fn {
                    params: b_params,
                    return_ty: b_ret,
                },
            )
            | (
                TypeKind::CFn {
                    params: a_params,
                    return_ty: a_ret,
                },
                TypeKind::CFn {
                    params: b_params,
                    return_ty: b_ret,
                },
            ) => {
                a_params.len() == b_params.len()
                    && a_params
                        .iter()
                        .zip(b_params)
                        .all(|(a, b)| self.generic_type_args_compatible(&a.node, &b.node))
                    && self.generic_type_args_compatible(&a_ret.node, &b_ret.node)
            }
            (TypeKind::Dyn { trait_name: a }, TypeKind::Dyn { trait_name: b }) => a == b,
            (TypeKind::Str, TypeKind::Ref { inner }) | (TypeKind::Ref { inner }, TypeKind::Str)
                if matches!(inner.node, TypeKind::Str) =>
            {
                true
            }
            _ => std::mem::discriminant(&a) == std::mem::discriminant(&b),
        }
    }

    pub(super) fn is_integer(t: &TypeKind) -> bool {
        matches!(
            t,
            TypeKind::Int8
                | TypeKind::Int16
                | TypeKind::Int32
                | TypeKind::Int64
                | TypeKind::Uint8
                | TypeKind::Uint16
                | TypeKind::Uint32
                | TypeKind::Uint64
                | TypeKind::Isize
                | TypeKind::Usize
        )
    }

    /// The constant result of `value as target`, matching the runtime cast
    /// lowering: integers wrap to the target width, integer to float rounds
    /// to nearest, float to integer truncates and saturates (NaN is 0), and
    /// f64 to f32 rounds. Constants of other casts pass through unchanged.
    pub(super) fn const_numeric_cast(
        value: ConstValue,
        source: &TypeKind,
        target: &TypeKind,
    ) -> Option<ConstValue> {
        let unsigned_source = matches!(
            source,
            TypeKind::Uint8 | TypeKind::Uint16 | TypeKind::Uint32 | TypeKind::Uint64 | TypeKind::Usize
        );
        let integer = |wide: i128| -> Option<ConstValue> {
            let narrowed = match target {
                TypeKind::Int8 => wide as i8 as i64,
                TypeKind::Int16 => wide as i16 as i64,
                TypeKind::Int32 => wide as i32 as i64,
                TypeKind::Uint8 => wide as u8 as i64,
                TypeKind::Uint16 => wide as u16 as i64,
                TypeKind::Uint32 => wide as u32 as i64,
                _ => wide as i64,
            };
            Some(ConstValue::Int(narrowed))
        };
        match value {
            ConstValue::Int(raw) if Self::is_integer(target) => {
                integer(if unsigned_source { raw as u64 as i128 } else { raw as i128 })
            }
            ConstValue::Int(raw) if matches!(target, TypeKind::Float32 | TypeKind::Float64) => {
                let single = matches!(target, TypeKind::Float32);
                let float = match (unsigned_source, single) {
                    (true, true) => raw as u64 as f32 as f64,
                    (true, false) => raw as u64 as f64,
                    (false, true) => raw as f32 as f64,
                    (false, false) => raw as f64,
                };
                Some(ConstValue::Float(float))
            }
            ConstValue::Float(float) if Self::is_integer(target) => {
                let saturated = match target {
                    TypeKind::Int8 => float as i8 as i64,
                    TypeKind::Int16 => float as i16 as i64,
                    TypeKind::Int32 => float as i32 as i64,
                    TypeKind::Uint8 => float as u8 as i64,
                    TypeKind::Uint16 => float as u16 as i64,
                    TypeKind::Uint32 => float as u32 as i64,
                    TypeKind::Uint64 | TypeKind::Usize => float as u64 as i64,
                    _ => float as i64,
                };
                Some(ConstValue::Int(saturated))
            }
            ConstValue::Float(float) if matches!(target, TypeKind::Float32) => {
                Some(ConstValue::Float(float as f32 as f64))
            }
            other => Some(other),
        }
    }

    pub(super) fn is_float(t: &TypeKind) -> bool {
        matches!(t, TypeKind::Float16 | TypeKind::Float32 | TypeKind::Float64)
    }

    /// Types for which `&T` can be implicitly coerced to `T` (and vice versa).
    pub(super) fn is_autoderef_value(t: &TypeKind) -> bool {
        Self::is_integer(t)
            || Self::is_float(t)
            || matches!(
                t,
                TypeKind::Bool
                    | TypeKind::Str
                    | TypeKind::RawPtr { .. }
                    | TypeKind::CFn { .. }
                    | TypeKind::Ref { .. }
                    | TypeKind::MutRef { .. }
            )
    }

    /// If `t` is `&U` where `U` is a value-like type, return `U`; otherwise return `t`.
    pub(super) fn autoderef_type(t: TypeKind) -> TypeKind {
        if let TypeKind::Ref { ref inner } | TypeKind::MutRef { ref inner } = t {
            if Self::is_autoderef_value(&inner.node) {
                return inner.node.clone();
            }
        }
        t
    }
}

/// Return the spelling that introduced a resolved binding in an expression.
/// The semantic annotation still covers the whole expression for type and
/// code-generation consumers; this narrower span is reserved for tooling that
/// must never replace an argument list or another surrounding construct.
fn binding_occurrence_span(expr: &Expr, binding: Option<&ResolvedBinding>) -> Option<Span> {
    binding?;
    match &expr.node {
        ExprKind::Ident(_) => Some(expr.span),
        ExprKind::Call { callee, .. } => binding_occurrence_span(callee, binding),
        ExprKind::Group(inner) => binding_occurrence_span(inner, binding),
        _ => None,
    }
}

fn type_contains_rawptr(ty: &TypeKind) -> bool {
    match ty {
        TypeKind::RawPtr { .. } => true,
        TypeKind::Ref { inner } | TypeKind::MutRef { inner } => type_contains_rawptr(&inner.node),
        TypeKind::Array { elem_ty, .. } => type_contains_rawptr(&elem_ty.node),
        TypeKind::FlexibleArray { elem_ty } => type_contains_rawptr(&elem_ty.node),
        TypeKind::Slice { elem_ty } => type_contains_rawptr(&elem_ty.node),
        TypeKind::CFn { .. } => true,
        _ => false,
    }
}

/// Primitive types with a direct C ABI representation. `@repr(C)` aggregates
/// are validated separately because they require their recorded field layout.
fn ffi_primitive(ty: &TypeKind) -> bool {
    matches!(
        ty,
        TypeKind::Int8
            | TypeKind::Int16
            | TypeKind::Int32
            | TypeKind::Int64
            | TypeKind::Uint8
            | TypeKind::Uint16
            | TypeKind::Uint32
            | TypeKind::Uint64
            | TypeKind::Isize
            | TypeKind::Usize
            | TypeKind::Float32
            | TypeKind::Float64
            | TypeKind::Bool
            | TypeKind::Void
            | TypeKind::RawPtr { .. }
            | TypeKind::CFn { .. }
    )
}

fn syscall_abi_type(ty: &TypeKind, allow_void: bool) -> bool {
    matches!(
        ty,
        TypeKind::Int8
            | TypeKind::Int16
            | TypeKind::Int32
            | TypeKind::Int64
            | TypeKind::Uint8
            | TypeKind::Uint16
            | TypeKind::Uint32
            | TypeKind::Uint64
            | TypeKind::Isize
            | TypeKind::Usize
            | TypeKind::Bool
            | TypeKind::Str
            | TypeKind::RawPtr { .. }
    ) || (allow_void && matches!(ty, TypeKind::Void))
}

fn ffi_aggregate_field(ty: &TypeKind) -> bool {
    if ffi_primitive(ty) && !matches!(ty, TypeKind::Void) {
        return true;
    }
    match ty {
        TypeKind::FlexibleArray { elem_ty } => {
            ffi_primitive(&elem_ty.node) && !matches!(elem_ty.node, TypeKind::Void)
        }
        _ => false,
    }
}

fn ffi_integer_bits(ty: &TypeKind) -> Option<usize> {
    match ty {
        TypeKind::Int8 | TypeKind::Uint8 | TypeKind::Bool => Some(8),
        TypeKind::Int16 | TypeKind::Uint16 => Some(16),
        TypeKind::Int32 | TypeKind::Uint32 => Some(32),
        TypeKind::Int64 | TypeKind::Uint64 | TypeKind::Isize | TypeKind::Usize => Some(64),
        _ => None,
    }
}

fn builtin_constructor_kind(name: &str, symbol: &Symbol) -> Option<&'static str> {
    if symbol.is_import || symbol.span.start != 0 || symbol.span.end != 0 {
        return None;
    }
    match name {
        "Some" => Some("Some"),
        "None" => Some("None"),
        "Ok" => Some("Ok"),
        "Err" => Some("Err"),
        _ => None,
    }
}

/// Whether the integer `expr` of literals is an operation that a constant does
/// not replace (`1 << n`).
fn computes_an_integer(expr: &Expr) -> bool {
    if crate::evaluation::literal_operand_value(expr).is_some() {
        return false;
    }
    match &expr.node {
        ExprKind::Group(inner) | ExprKind::Unary { expr: inner, .. } => computes_an_integer(inner),
        ExprKind::Match { arms, .. } => arms.iter().any(|arm| computes_an_integer(&arm.expr)),
        ExprKind::ArrayLit(elems) => elems.iter().any(computes_an_integer),
        ExprKind::Binary { .. } => true,
        _ => false,
    }
}

/// Where an integer gets its type from, in the order in which arms or
/// elements together count as one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum IntegerSource {
    /// A literal, or a choice of literals: the type of its place.
    Literal,
    /// Computed from literals (`1 << n`): the type of its place, unless its
    /// own type holds every value of that one.
    Computed,
    /// It has a type.
    Value,
}

/// The parameter a hidden `qo` argument is passed to (`parse_qo`): its
/// declared type, or for one that mentions the callee's type parameters,
/// that type with them left open (`TypeKind::Error`).
#[derive(Clone)]
pub(super) enum QoParameter {
    Declared(TypeKind),
    Generic(TypeKind),
}

pub(super) fn type_contains_error(ty: &TypeKind) -> bool {
    match ty {
        TypeKind::Error => true,
        TypeKind::Ref { inner } | TypeKind::MutRef { inner } | TypeKind::RawPtr { inner, .. } => {
            type_contains_error(&inner.node)
        }
        TypeKind::Array { elem_ty, .. }
        | TypeKind::FlexibleArray { elem_ty }
        | TypeKind::Slice { elem_ty } => type_contains_error(&elem_ty.node),
        TypeKind::Named { type_args, .. } => {
            type_args.iter().any(|arg| type_contains_error(&arg.node))
        }
        TypeKind::Fn { params, return_ty } | TypeKind::CFn { params, return_ty } => {
            params.iter().any(|param| type_contains_error(&param.node))
                || type_contains_error(&return_ty.node)
        }
        _ => false,
    }
}

fn type_contains_self(ty: &TypeKind) -> bool {
    match ty {
        TypeKind::Named { name, type_args } => {
            (name == "Self" && type_args.is_empty())
                || type_args.iter().any(|arg| type_contains_self(&arg.node))
        }
        TypeKind::Ref { inner } | TypeKind::MutRef { inner } | TypeKind::RawPtr { inner, .. } => {
            type_contains_self(&inner.node)
        }
        TypeKind::Array { elem_ty, .. }
        | TypeKind::FlexibleArray { elem_ty }
        | TypeKind::Slice { elem_ty } => type_contains_self(&elem_ty.node),
        TypeKind::Fn { params, return_ty } | TypeKind::CFn { params, return_ty } => {
            params.iter().any(|param| type_contains_self(&param.node))
                || type_contains_self(&return_ty.node)
        }
        _ => false,
    }
}

fn substitute_self_type(ty: &TypeKind, concrete: &TypeKind) -> TypeKind {
    match ty {
        TypeKind::Named { name, type_args } if name == "Self" && type_args.is_empty() => {
            concrete.clone()
        }
        TypeKind::Named { name, type_args } => TypeKind::Named {
            name: name.clone(),
            type_args: type_args
                .iter()
                .map(|arg| Spanned::new(substitute_self_type(&arg.node, concrete), arg.span))
                .collect(),
        },
        TypeKind::Ref { inner } => TypeKind::Ref {
            inner: Box::new(Spanned::new(
                substitute_self_type(&inner.node, concrete),
                inner.span,
            )),
        },
        TypeKind::MutRef { inner } => TypeKind::MutRef {
            inner: Box::new(Spanned::new(
                substitute_self_type(&inner.node, concrete),
                inner.span,
            )),
        },
        TypeKind::RawPtr { inner, exclusive } => TypeKind::RawPtr {
            exclusive: *exclusive,
            inner: Box::new(Spanned::new(
                substitute_self_type(&inner.node, concrete),
                inner.span,
            )),
        },
        TypeKind::Array { elem_ty, len } => TypeKind::Array {
            elem_ty: Box::new(Spanned::new(
                substitute_self_type(&elem_ty.node, concrete),
                elem_ty.span,
            )),
            len: *len,
        },
        TypeKind::FlexibleArray { elem_ty } => TypeKind::FlexibleArray {
            elem_ty: Box::new(Spanned::new(
                substitute_self_type(&elem_ty.node, concrete),
                elem_ty.span,
            )),
        },
        TypeKind::Slice { elem_ty } => TypeKind::Slice {
            elem_ty: Box::new(Spanned::new(
                substitute_self_type(&elem_ty.node, concrete),
                elem_ty.span,
            )),
        },
        TypeKind::Fn { params, return_ty } => TypeKind::Fn {
            params: params
                .iter()
                .map(|param| Spanned::new(substitute_self_type(&param.node, concrete), param.span))
                .collect(),
            return_ty: Box::new(Spanned::new(
                substitute_self_type(&return_ty.node, concrete),
                return_ty.span,
            )),
        },
        TypeKind::CFn { params, return_ty } => TypeKind::CFn {
            params: params
                .iter()
                .map(|param| Spanned::new(substitute_self_type(&param.node, concrete), param.span))
                .collect(),
            return_ty: Box::new(Spanned::new(
                substitute_self_type(&return_ty.node, concrete),
                return_ty.span,
            )),
        },
        _ => ty.clone(),
    }
}

/// The parameters `count` explicit type arguments of a generic type's
/// function name: every parameter (`all`, the impl's first) or only the
/// function's own.
fn explicitly_named_params<'a>(all: &'a [String], own: &'a [String], count: usize) -> Option<&'a [String]> {
    if count == all.len() {
        Some(all)
    } else if count == own.len() {
        Some(own)
    } else {
        None
    }
}

/// Bind the impl parameters of a static call `Type.function(..)` from the
/// declared type of its result: `Bag[K]` against `Bag[i64]` binds `K = i64`,
/// matched per type argument (the leaf names compare, since a declared type
/// may be module-qualified). A bare `K` result binds nothing: the declared
/// type may be a conversion target. Existing bindings are kept.
fn bind_impl_params_from_result(
    result: &TypeKind,
    expected: &TypeKind,
    impl_params: &[String],
    subst: &mut std::collections::HashMap<String, TypeKind>,
) {
    let (
        TypeKind::Named { name, type_args },
        TypeKind::Named {
            name: expected_name,
            type_args: expected_args,
        },
    ) = (result, expected)
    else {
        return;
    };
    if impl_params.is_empty()
        || type_args.len() != expected_args.len()
        || name.rsplit('.').next() != expected_name.rsplit('.').next()
    {
        return;
    }
    for (param, argument) in type_args.iter().zip(expected_args) {
        infer_type_subst(&param.node, &argument.node, impl_params, subst);
    }
}

/// Generic intrinsics and imports dispatch on their arguments directly.
pub(super) fn dispatches_on_arguments(symbol: &Symbol) -> bool {
    symbol.attributes.iter().any(|attribute| matches!(attribute.as_str(), "intrinsic" | "syscall" | "api"))
}

/// The type arguments of an expected type that are known: an open one
/// (`Option[<error>]` for a callee's `Option[T]`) binds nothing.
fn known_type_arguments(params: &[String], arguments: Vec<Type>) -> impl Iterator<Item = (String, TypeKind)> {
    params
        .iter()
        .cloned()
        .zip(arguments.into_iter().map(|argument| argument.node))
        .filter(|(_, argument)| !matches!(argument, TypeKind::Error))
}

/// Whether `value` is no call, or one of `Some`, `Ok` or `Err`.
fn is_sum_constructor_or_value(value: &Expr) -> bool {
    match &strip_expr_groups(value).node {
        ExprKind::Call { callee, .. } => matches!(&callee.node, ExprKind::Ident(name)
            if matches!(name.rsplit('.').next(), Some("Some" | "Ok" | "Err"))),
        ExprKind::MethodCall { object, method, .. } => {
            matches!(&object.node, ExprKind::Ident(name) if name == "Option" || name == "Result")
                && matches!(method.as_str(), "Some" | "Ok" | "Err")
        }
        _ => true,
    }
}

/// Fill the open parts of `ty` from the same places of `known`. What `ty`
/// already says stays: a place where the two differ is for the caller to
/// compare.
fn fill_open_type(ty: &mut TypeKind, known: &TypeKind) {
    match (ty, known) {
        (TypeKind::Named { name, type_args }, TypeKind::Named { name: known_name, type_args: known_args })
            if name == known_name && type_args.len() == known_args.len() =>
        {
            for (argument, known) in type_args.iter_mut().zip(known_args) {
                fill_open_type(&mut argument.node, &known.node);
            }
        }
        (TypeKind::Array { elem_ty, len }, TypeKind::Array { elem_ty: known, len: known_len }) if len == known_len => {
            fill_open_type(&mut elem_ty.node, &known.node);
        }
        (TypeKind::Fn { return_ty, .. }, TypeKind::Fn { return_ty: known, .. }) => {
            fill_open_type(&mut return_ty.node, &known.node);
        }
        (open @ TypeKind::Error, known) => *open = without_diverging_payloads(known.clone()),
        _ => {}
    }
}

/// `ty` with its `!` payloads left open: `Some(panic(..))` is no value, so it
/// does not make the `None` beside it an `Option[!]`.
fn without_diverging_payloads(mut ty: TypeKind) -> TypeKind {
    match &mut ty {
        TypeKind::Never => return TypeKind::Error,
        TypeKind::Named { type_args, .. } => {
            for argument in type_args {
                argument.node = without_diverging_payloads(std::mem::replace(&mut argument.node, TypeKind::Error));
            }
        }
        TypeKind::Array { elem_ty, .. } => {
            elem_ty.node = without_diverging_payloads(std::mem::replace(&mut elem_ty.node, TypeKind::Error));
        }
        _ => {}
    }
    ty
}

/// Whether the declared result type can bind `param`
/// (`bind_impl_params_from_result`): the result names it in a type argument.
fn result_type_arguments_mention(result: &TypeKind, param: &str) -> bool {
    let param = [param.to_string()];
    matches!(result, TypeKind::Named { type_args, .. }
        if type_args.iter().any(|argument| super::type_mentions_params(&argument.node, &param)))
}

/// Keep enough context for closures and sum constructors to infer an open
/// callee parameter without mistaking a caller's types for callee binders.
fn contextual_call_parameter(
    param: &TypeKind,
    binders: &[String],
    substitution: &std::collections::HashMap<String, TypeKind>,
) -> TypeKind {
    let open = |name: &String| binders.contains(name) && !substitution.contains_key(name);
    let open_type = |ty: &TypeKind| {
        matches!(ty, TypeKind::Named { name, type_args } if type_args.is_empty() && open(name))
    };
    let contextual_slot = |ty: &Type| {
        let node = if open_type(&ty.node) {
            TypeKind::Error
        } else {
            substitute_type_kind(&ty.node, substitution)
        };
        Spanned::new(node, ty.span)
    };

    match param {
        TypeKind::Fn { params, return_ty } => TypeKind::Fn {
            params: params
                .iter()
                .map(|param| Spanned::new(substitute_type_kind(&param.node, substitution), param.span))
                .collect(),
            return_ty: Box::new(contextual_slot(return_ty)),
        },
        TypeKind::Named { name, type_args }
            if matches!((name.rsplit('.').next(), type_args.len()), (Some("Option"), 1) | (Some("Result"), 2)) =>
        {
            TypeKind::Named {
                name: name.clone(),
                type_args: type_args
                    .iter()
                    .map(|ty| Spanned::new(contextual_call_parameter(&ty.node, binders, substitution), ty.span))
                    .collect(),
            }
        }
        other => {
            let uninferred: Vec<String> = binders.iter().filter(|name| open(name)).cloned().collect();
            if super::type_mentions_params(other, &uninferred) {
                TypeKind::Error
            } else {
                substitute_type_kind(other, substitution)
            }
        }
    }
}

/// Substitute generic type parameters with concrete types.
pub(crate) fn substitute_type_kind(
    ty: &TypeKind,
    subst: &std::collections::HashMap<String, TypeKind>,
) -> TypeKind {
    match ty {
        TypeKind::Named { name, type_args } if type_args.is_empty() => {
            if let Some(concrete) = subst.get(name) {
                concrete.clone()
            } else {
                ty.clone()
            }
        }
        TypeKind::Named { name, type_args } => {
            let new_args: Vec<Type> = type_args
                .iter()
                .map(|a| {
                    let new_node = substitute_type_kind(&a.node, subst);
                    Spanned::new(new_node, a.span)
                })
                .collect();
            TypeKind::Named {
                name: name.clone(),
                type_args: new_args,
            }
        }
        TypeKind::Ref { inner } => TypeKind::Ref {
            inner: Box::new(Spanned::new(
                substitute_type_kind(&inner.node, subst),
                inner.span,
            )),
        },
        TypeKind::MutRef { inner } => TypeKind::MutRef {
            inner: Box::new(Spanned::new(
                substitute_type_kind(&inner.node, subst),
                inner.span,
            )),
        },
        TypeKind::RawPtr { inner, exclusive } => TypeKind::RawPtr {
            exclusive: *exclusive,
            inner: Box::new(Spanned::new(
                substitute_type_kind(&inner.node, subst),
                inner.span,
            )),
        },
        TypeKind::Array { elem_ty, len } => TypeKind::Array {
            elem_ty: Box::new(Spanned::new(
                substitute_type_kind(&elem_ty.node, subst),
                elem_ty.span,
            )),
            len: *len,
        },
        TypeKind::FlexibleArray { elem_ty } => TypeKind::FlexibleArray {
            elem_ty: Box::new(Spanned::new(
                substitute_type_kind(&elem_ty.node, subst),
                elem_ty.span,
            )),
        },
        TypeKind::Slice { elem_ty } => TypeKind::Slice {
            elem_ty: Box::new(Spanned::new(
                substitute_type_kind(&elem_ty.node, subst),
                elem_ty.span,
            )),
        },
        TypeKind::Fn { params, return_ty } => TypeKind::Fn {
            params: params
                .iter()
                .map(|param| Spanned::new(substitute_type_kind(&param.node, subst), param.span))
                .collect(),
            return_ty: Box::new(Spanned::new(
                substitute_type_kind(&return_ty.node, subst),
                return_ty.span,
            )),
        },
        TypeKind::CFn { params, return_ty } => TypeKind::CFn {
            params: params
                .iter()
                .map(|param| Spanned::new(substitute_type_kind(&param.node, subst), param.span))
                .collect(),
            return_ty: Box::new(Spanned::new(
                substitute_type_kind(&return_ty.node, subst),
                return_ty.span,
            )),
        },
        other => other.clone(),
    }
}

/// Infer a type substitution by matching a param type (possibly containing generic params)
/// against a concrete arg type. Binds generic param names → concrete types in `subst`.
/// The attribute of a local bound from `&items!` of a variadic parameter
/// (see `Analyzer::local_attributes`). Uses `#` so source `@...` attributes
/// cannot spell it.
const VARIADIC_BUFFER_REFERENCE: &str = "#variadic_buffer_reference";

/// A primitive scalar, copied out of a reference for a by-value `self`.
fn is_scalar_copy_type(ty: &TypeKind) -> bool {
    matches!(
        ty,
        TypeKind::Bool
            | TypeKind::Int8
            | TypeKind::Int16
            | TypeKind::Int32
            | TypeKind::Int64
            | TypeKind::Uint8
            | TypeKind::Uint16
            | TypeKind::Uint32
            | TypeKind::Uint64
            | TypeKind::Isize
            | TypeKind::Usize
            | TypeKind::Float16
            | TypeKind::Float32
            | TypeKind::Float64
    )
}

/// Whether a trait signature type names `Self`.
pub(super) fn type_mentions_self(ty: &TypeKind) -> bool {
    match ty {
        TypeKind::Named { name, type_args } => {
            name == "Self" || type_args.iter().any(|argument| type_mentions_self(&argument.node))
        }
        TypeKind::Ref { inner } | TypeKind::MutRef { inner } | TypeKind::RawPtr { inner, .. } => type_mentions_self(&inner.node),
        TypeKind::Array { elem_ty, .. } | TypeKind::Slice { elem_ty } => type_mentions_self(&elem_ty.node),
        TypeKind::Fn { params, return_ty } => {
            params.iter().any(|param| type_mentions_self(&param.node)) || type_mentions_self(&return_ty.node)
        }
        _ => false,
    }
}

pub(super) fn is_string_view_type(ty: &TypeKind) -> bool {
    match ty {
        TypeKind::Str => true,
        TypeKind::Ref { inner } | TypeKind::MutRef { inner } => is_string_view_type(&inner.node),
        _ => false,
    }
}

fn parse_method_suffix(ty: &TypeKind) -> Option<&'static str> {
    match ty {
        TypeKind::Int8 => Some("i8"),
        TypeKind::Int16 => Some("i16"),
        TypeKind::Int32 => Some("i32"),
        TypeKind::Int64 => Some("i64"),
        TypeKind::Uint8 => Some("u8"),
        TypeKind::Uint16 => Some("u16"),
        TypeKind::Uint32 => Some("u32"),
        TypeKind::Uint64 => Some("u64"),
        TypeKind::Isize => Some("isize"),
        TypeKind::Usize => Some("usize"),
        TypeKind::Float32 => Some("f32"),
        TypeKind::Float64 => Some("f64"),
        _ => None,
    }
}

/// Infer generic parameters embedded in a struct field type. Unlike variadic
/// call inference, this follows the shape of arrays and slices on both sides.
pub(super) fn infer_struct_type_subst(
    field_ty: &TypeKind,
    value_ty: &TypeKind,
    generic_params: &[String],
    subst: &mut std::collections::HashMap<String, TypeKind>,
) {
    match (field_ty, value_ty) {
        (TypeKind::Named { name, type_args }, value) if type_args.is_empty() => {
            if generic_params.contains(name) {
                subst.entry(name.clone()).or_insert_with(|| value.clone());
            }
        }
        (
            TypeKind::Named {
                name: field_name,
                type_args: field_args,
            },
            TypeKind::Named {
                name: value_name,
                type_args: value_args,
            },
        ) if field_name == value_name => {
            for (field_arg, value_arg) in field_args.iter().zip(value_args) {
                infer_struct_type_subst(&field_arg.node, &value_arg.node, generic_params, subst);
            }
        }
        (
            TypeKind::Array {
                elem_ty: field_elem,
                len: field_len,
            },
            TypeKind::Array {
                elem_ty: value_elem,
                len: value_len,
            },
        ) if field_len == value_len => {
            infer_struct_type_subst(&field_elem.node, &value_elem.node, generic_params, subst)
        }
        (
            TypeKind::Slice {
                elem_ty: field_elem,
            },
            TypeKind::Slice {
                elem_ty: value_elem,
            },
        )
        | (
            TypeKind::FlexibleArray {
                elem_ty: field_elem,
            },
            TypeKind::FlexibleArray {
                elem_ty: value_elem,
            },
        ) => infer_struct_type_subst(&field_elem.node, &value_elem.node, generic_params, subst),
        (TypeKind::Ref { inner: field }, TypeKind::Ref { inner: value })
        | (TypeKind::Ref { inner: field }, TypeKind::MutRef { inner: value })
        | (TypeKind::MutRef { inner: field }, TypeKind::MutRef { inner: value })
        | (TypeKind::RawPtr { inner: field, .. }, TypeKind::RawPtr { inner: value, .. }) => {
            infer_struct_type_subst(&field.node, &value.node, generic_params, subst);
        }
        _ => {}
    }
}

/// Returns the concrete arguments of a named receiver after peeling its
/// reference layers. Inherent methods are declared on the owner type, while
/// calls may use an `&Owner[T]` or `&Owner[T]!` view of that same owner.
fn receiver_named_type_args(ty: &TypeKind) -> Vec<crate::parser::ast::Spanned<TypeKind>> {
    match ty {
        TypeKind::Named { type_args, .. } => type_args.clone(),
        TypeKind::Ref { inner } | TypeKind::MutRef { inner } => {
            receiver_named_type_args(&inner.node)
        }
        _ => Vec::new(),
    }
}

fn receiver_is_named_type(ty: &TypeKind) -> bool {
    match ty {
        TypeKind::Named { .. } => true,
        TypeKind::Ref { inner } | TypeKind::MutRef { inner } => receiver_is_named_type(&inner.node),
        _ => false,
    }
}

fn addressable_ident(expr: &Expr) -> Option<&str> {
    match &expr.node {
        ExprKind::Ident(name) => Some(name),
        ExprKind::Group(inner) => addressable_ident(inner),
        _ => None,
    }
}

impl Analyzer {
    /// A reference parameter (`p`) or a field reached through one (`&p.a.b`).
    /// Every arm of `match scrutinee` yields a payload its pattern bound from
    /// a named place, a lexical reference, or diverges.
    fn match_yields_lexical_references(&self, scrutinee: &Expr, arms: &[MatchArm]) -> bool {
        // Arms that bind nothing (`if c { a } else { b }`) cannot reach the
        // scrutinee's storage: each yields a lexical reference whose origins
        // the ownership pass joins.
        let unbound = arms.iter().all(|arm| {
            crate::parser::ast::pattern_all_bindings(&arm.pattern).is_empty()
                && (is_lexical_reference_expr(&arm.expr) || self.expr_diverges(&arm.expr))
        });
        // `match &o` inspects the place `o` (plan C20ad): a binding of a
        // payload reference is the stored reference itself.
        let place = match &strip_expr_groups(scrutinee).node {
            ExprKind::Unary { op: UnaryOpKind::Ref | UnaryOpKind::RefMut, expr: place } => place.as_ref(),
            _ => scrutinee,
        };
        unbound
            || (addressable_place_root(place).is_some() || is_lexical_call(place))
                && arms.iter().all(|arm| {
                    (arm_yields_place_reference(arm) && !self.arm_lends_its_binding(arm)) || self.expr_diverges(&arm.expr)
                })
    }

    /// Whether an arm's result borrows one of its own by-value bindings
    /// through a call: `e.me()` or `id(&e)` of `match v { e: .. }` returns a
    /// reference into the arm's copy, which ends with the arm (plan C20gk),
    /// also through a call chain (`e.me().me()`, `(&e).me()`), a nested
    /// `match` or `if`, or a value holding the reference (`Some(e.me())`;
    /// batch 5 review). A binding that is itself a reference (`Some(r):
    /// r.me()`), or a reference stored in one (`e.r.me()`), lends its
    /// referent.
    fn arm_lends_its_binding(&self, arm: &MatchArm) -> bool {
        let bindings = crate::parser::ast::pattern_all_bindings(&arm.pattern);
        self.expr_lends_binding(&arm.expr, &bindings)
    }

    /// Whether the value of `expr` may hold a reference into the storage of
    /// one of `bindings` (by-value pattern bindings). Only a value whose type
    /// can carry a reference or view does: an index or count computed from
    /// the binding (`a.get_ref(e.idx())`, `S { n: cnt(&e) }`) lends nothing
    /// (batch 5 review round 2).
    fn expr_lends_binding(&self, expr: &Expr, bindings: &[String]) -> bool {
        let expr = strip_expr_groups(expr);
        let annotated = self.latest_annotation(expr.span).and_then(|annotation| annotation.ty.as_ref());
        if annotated.is_some_and(|ty| !self.bc_may_hold_storage_reference(ty) && !self.bc_may_hold_borrowed_views(ty)) {
            return false;
        }
        match &expr.node {
            ExprKind::Unary { op: UnaryOpKind::Ref | UnaryOpKind::RefMut, expr: place } => {
                self.place_in_binding(place, bindings)
            }
            ExprKind::Try { expr: inner } => self.expr_lends_binding(inner, bindings),
            // A projection of a value holding such a reference may hold it.
            ExprKind::Field { object, .. } | ExprKind::Index { object, .. } => {
                self.expr_lends_binding(object, bindings)
            }
            // A method may borrow its receiver place (`e.me()`, `e.a[0].me()`,
            // `e.me().inner.mi()`) or return what a lending receiver value or
            // argument holds.
            ExprKind::MethodCall { object, args, named_args, .. } => {
                self.place_in_binding(object, bindings)
                    || self.expr_lends_binding(object, bindings)
                    || args
                        .iter()
                        .chain(named_args.iter().map(|(_, arg)| arg))
                        .any(|arg| self.expr_lends_binding(arg, bindings))
            }
            ExprKind::Call { args, named_args, .. } => args
                .iter()
                .chain(named_args.iter().map(|(_, arg)| arg))
                .any(|arg| self.expr_lends_binding(arg, bindings)),
            ExprKind::StructInit { fields, .. } => {
                fields.iter().any(|(_, value)| self.expr_lends_binding(value, bindings))
            }
            ExprKind::ArrayLit(values) => values.iter().any(|value| self.expr_lends_binding(value, bindings)),
            // An `if` value is a `match` on its condition.
            ExprKind::Match { arms, .. } => arms.iter().any(|arm| self.expr_lends_binding(&arm.expr, bindings)),
            _ => false,
        }
    }

    /// Whether place `expr` lies in the storage of one of `bindings`: the
    /// binding itself, a field or element of it, or the referent of a
    /// reference that lends it. A binding that is a reference (`Some(r):
    /// r.me()`), or a reference stored in one (`e.r.me()`), designates its
    /// referent instead.
    fn place_in_binding(&self, expr: &Expr, bindings: &[String]) -> bool {
        let expr = strip_expr_groups(expr);
        let is_reference = self
            .latest_annotation(expr.span)
            .and_then(|annotation| annotation.ty.as_ref())
            .is_some_and(|ty| matches!(self.resolve_type_aliases(ty), TypeKind::Ref { .. } | TypeKind::MutRef { .. }));
        if is_reference {
            return self.expr_lends_binding(expr, bindings);
        }
        match &expr.node {
            // What a call does with a binding that owns its value is known to
            // the ownership pass (`bc_reject_view_of_arm_binding`), which
            // tracks no loans of `Copy` values.
            ExprKind::Ident(name) => {
                bindings.iter().any(|binding| binding == name)
                    && !self
                        .latest_annotation(expr.span)
                        .and_then(|annotation| annotation.ty.as_ref())
                        .is_some_and(|ty| self.bc_is_move_type(ty))
            }
            ExprKind::Field { object, .. } | ExprKind::Index { object, .. } => self.place_in_binding(object, bindings),
            ExprKind::Unary { op: UnaryOpKind::Deref, expr: reference } => self.expr_lends_binding(reference, bindings),
            _ => false,
        }
    }

    /// The position of the latest annotation of `span`.
    pub(super) fn latest_annotation_position(&self, span: crate::parser::ast::Span) -> Option<usize> {
        let mut index = self.annotation_positions.borrow_mut();
        let (indexed, positions) = &mut *index;
        if *indexed > self.annotated_exprs.len() {
            positions.clear();
            *indexed = 0;
        }
        for (position, annotation) in self.annotated_exprs.iter().enumerate().skip(*indexed) {
            positions.insert((annotation.span.start, annotation.span.end), position);
        }
        *indexed = self.annotated_exprs.len();
        positions
            .get(&(span.start, span.end))
            .copied()
            .filter(|position| {
                let found = self.annotated_exprs[*position].span;
                found.start == span.start && found.end == span.end
            })
    }

    /// The latest annotation of `span`.
    pub(super) fn latest_annotation(&self, span: crate::parser::ast::Span) -> Option<&ExprAnnotation> {
        self.latest_annotation_position(span).map(|position| &self.annotated_exprs[position])
    }

    fn expr_diverges(&self, expr: &Expr) -> bool {
        self.latest_annotation(expr.span)
            .and_then(|annotation| annotation.ty.as_ref())
            .is_some_and(|ty| matches!(ty, TypeKind::Never))
    }

    /// See `contains_unsupported_function_value`.
    fn unsupported_function_value(&self, ty: &TypeKind) -> bool {
        contains_unsupported_function_value(ty, false)
    }

    /// Like `unsupported_function_value`, also behind references, raw
    /// pointers and C function types (declared fields and type arguments).
    fn unsupported_declared_function_value(&self, ty: &TypeKind) -> bool {
        contains_unsupported_function_value(ty, true)
    }

    fn is_parameter_reference(&self, expr: &Expr) -> bool {
        let reference_parameter = |name: &str| {
            self.resolve_symbol(name).is_some_and(|symbol| {
                symbol.kind == SymbolKind::Parameter
                    && symbol.ty.as_ref().is_some_and(|ty| {
                        matches!(self.resolve_type_aliases(ty), TypeKind::Ref { .. } | TypeKind::MutRef { .. })
                    })
            })
        };
        let parameter = |name: &str| {
            self.resolve_symbol(name).is_some_and(|symbol| symbol.kind == SymbolKind::Parameter)
        };
        // A local reference binding (`const r: &i32 = a; ret r;`, plan item
        // 40): the ownership pass checks that its referents are parameters
        // (`bc_reject_reference_escape`) and result retention follows it.
        let reference_local = |name: &str| {
            self.resolve_symbol(name).is_some_and(|symbol| {
                matches!(symbol.kind, SymbolKind::Variable { .. })
                    && symbol.ty.as_ref().is_some_and(|ty| {
                        matches!(self.resolve_type_aliases(ty), TypeKind::Ref { .. } | TypeKind::MutRef { .. })
                    })
            })
        };
        match &expr.node {
            ExprKind::Group(inner) => self.is_parameter_reference(inner),
            ExprKind::Ident(name) => reference_parameter(name) || reference_local(name),
            // A reference stored in a parameter's field (`ret self.r`,
            // `ret holder.r`) borrows what the argument borrows (D-038).
            ExprKind::Field { .. } => addressable_place_root(expr).is_some_and(parameter),
            // An element of a parameter (`ret xs[0]` of `...xs: &T`).
            ExprKind::Index { object, .. } => addressable_place_root(object).is_some_and(parameter),
            // The reference a parameter `rr: &&T` points to (`ret *rr`).
            ExprKind::Unary { op: UnaryOpKind::Deref, expr: inner } => {
                self.is_parameter_reference(inner) || addressable_place_root(inner).is_some_and(parameter)
            }
            // A payload bound from a parameter (`match e { Has(r) => r }`).
            // Also through `&param.field` (`match &b.o { Some(ref v): v, .. }`,
            // plan C20bv): a `ref` binding points into the parameter.
            ExprKind::Match { scrutinee, arms } => {
                let place = match &strip_expr_groups(scrutinee).node {
                    ExprKind::Unary { op: UnaryOpKind::Ref | UnaryOpKind::RefMut, expr: inner } => inner.as_ref(),
                    _ => scrutinee.as_ref(),
                };
                // Or a local reference (`const r = &b.o; match r { .. }`,
                // plan C20bv): the ownership pass checks what it borrows
                // (`bc_reject_reference_escape`), as for `ret r`.
                (addressable_place_root(place).is_some_and(parameter)
                    || addressable_ident(place).is_some_and(reference_local))
                    && arms.iter().all(|arm| match &strip_expr_groups(&arm.expr).node {
                        ExprKind::Ident(name)
                            if crate::parser::ast::pattern_all_bindings(&arm.pattern).contains(name) =>
                        {
                            true
                        }
                        // The reference a payload binding points to
                        // (`Some(pp): *pp` with `pp: &&String`, plan C20ao):
                        // the ownership pass checks what it borrows.
                        // A raw pointer binding is the author's `unsafe` matter
                        // and stays rejected (review of C20ao).
                        ExprKind::Unary { op: UnaryOpKind::Deref, expr: inner }
                            if matches!(&strip_expr_groups(inner).node, ExprKind::Ident(name)
                                if crate::parser::ast::pattern_all_bindings(&arm.pattern).contains(name))
                                && self
                                    .latest_annotation(inner.span)
                                    .and_then(|annotation| annotation.ty.as_ref())
                                    .is_some_and(|ty| {
                                        matches!(self.resolve_type_aliases(ty), TypeKind::Ref { .. } | TypeKind::MutRef { .. })
                                    }) =>
                        {
                            true
                        }
                        _ => self.is_parameter_reference(&arm.expr) || self.expr_diverges(&arm.expr),
                    })
            }
            ExprKind::Unary { op: UnaryOpKind::Ref, expr: inner }
                if matches!(inner.node, ExprKind::Field { .. }) =>
            {
                addressable_place_root(inner).is_some_and(reference_parameter)
            }
            // `&a[i]` of a fixed array behind a reference parameter
            // (`fn first(a: &[i32; 2]) &i32 { ret &a[0]; }`, plan item 53).
            ExprKind::Unary { op: UnaryOpKind::Ref | UnaryOpKind::RefMut, expr: inner }
                if matches!(inner.node, ExprKind::Index { .. }) =>
            {
                let mut place = inner.as_ref();
                while let ExprKind::Index { object, .. } | ExprKind::Field { object, .. } = &strip_expr_groups(place).node {
                    place = object;
                }
                addressable_ident(place).is_some_and(reference_parameter)
            }
            // A reference-returning call derives its result from its reference
            // arguments and borrowed receiver (checked at its own `ret`).
            ExprKind::Call { args, named_args, .. } => args
                .iter()
                .chain(named_args.iter().map(|(_, arg)| arg))
                .all(|argument| self.is_parameter_derived_argument(argument)),
            ExprKind::MethodCall { object, args, named_args, .. } => {
                let static_call = addressable_place_root(object).is_some_and(|root| {
                    self.resolve_symbol(root)
                        .is_some_and(|symbol| !matches!(symbol.kind, SymbolKind::Variable { .. } | SymbolKind::Parameter))
                });
                (static_call
                    || addressable_place_root(object).is_some_and(reference_parameter)
                    || self.is_parameter_reference(object))
                    && args
                        .iter()
                        .chain(named_args.iter().map(|(_, arg)| arg))
                        .all(|argument| self.is_parameter_derived_argument(argument))
            }
            _ => false,
        }
    }

    /// A call argument that cannot be the source of a reference result
    /// (a non-reference value) or a reference derived from a parameter.
    fn is_parameter_derived_argument(&self, argument: &Expr) -> bool {
        let reference = self
            .latest_annotation(argument.span)
            .and_then(|annotation| annotation.ty.as_ref())
            .is_none_or(|ty| {
                matches!(self.resolve_type_aliases(ty), TypeKind::Ref { .. } | TypeKind::MutRef { .. })
            });
        !reference || self.is_parameter_reference(argument)
    }
}

/// The local or parameter at the root of an addressable place: `x` or a
/// field chain `x.a.b` (fields of a struct reached through a reference too).
pub(super) fn addressable_place_root(expr: &Expr) -> Option<&str> {
    match &expr.node {
        ExprKind::Field { object, .. } => addressable_place_root(object),
        _ => addressable_ident(expr),
    }
}

fn address_of_ident(expr: &Expr) -> Option<&str> {
    match &expr.node {
        ExprKind::Group(inner) => address_of_ident(inner),
        ExprKind::Unary {
            op: UnaryOpKind::Ref | UnaryOpKind::RefMut,
            expr: inner,
        } => addressable_ident(inner),
        _ => None,
    }
}

/// D-037 stage 2a: a field or payload may be a shared reference `&T`, whose
/// region the borrow checker infers. Exclusive references (`&T!`) and
/// references nested in other types (`Option[&T]`, arrays) are not yet
/// supported.
fn reference_field_restriction(ty: &TypeKind) -> Option<&'static str> {
    match ty {
        TypeKind::Ref { inner } | TypeKind::MutRef { inner } if !matches!(inner.node, TypeKind::Str) => {
            contains_untracked_reference(&inner.node)
                .then_some("cannot store a reference to a reference-returning function type yet")
        }
        _ => contains_untracked_reference(ty)
            .then_some("cannot store a reference-returning function type yet"),
    }
}

fn contains_non_string_reference(ty: &TypeKind) -> bool {
    match ty {
        TypeKind::Ref { inner } | TypeKind::MutRef { inner } => {
            !matches!(inner.node, TypeKind::Str)
        }
        TypeKind::Named { type_args, .. } => type_args
            .iter()
            .any(|argument| contains_non_string_reference(&argument.node)),
        TypeKind::Array { elem_ty, .. }
        | TypeKind::Slice { elem_ty }
        | TypeKind::FlexibleArray { elem_ty } => contains_non_string_reference(&elem_ty.node),
        TypeKind::Fn { return_ty, .. } | TypeKind::CFn { return_ty, .. } => {
            contains_non_string_reference(&return_ty.node)
        }
        _ => false,
    }
}

/// D-037 item 2: references nested in generic arguments, `Option`, `Array`
/// and fixed arrays are tracked like plain reference fields. Still
/// rejected inside such a type: references to references (`Option[&&T]`,
/// `&Option[&T]`), slices and C flexible arrays of references, and
/// functions returning references (closures: item 4). A top-level reference
/// follows the plain reference rules instead.
fn contains_nested_non_string_reference(ty: &TypeKind) -> bool {
    match ty {
        TypeKind::Ref { .. } | TypeKind::MutRef { .. } => false,
        other => contains_untracked_reference(other),
    }
}

fn contains_untracked_reference(ty: &TypeKind) -> bool {
    match ty {
        // A reference to a value holding references (`&&T`, `&Option[&T]`)
        // is tracked like a reference to a holder (D-038 item 2).
        TypeKind::Ref { inner } | TypeKind::MutRef { inner } => contains_untracked_reference(&inner.node),
        TypeKind::Named { type_args, .. } => type_args
            .iter()
            .any(|argument| contains_untracked_reference(&argument.node)),
        TypeKind::Array { elem_ty, .. } | TypeKind::Slice { elem_ty } => contains_untracked_reference(&elem_ty.node),
        TypeKind::FlexibleArray { elem_ty } => contains_non_string_reference(&elem_ty.node),
        // A Quazi function value holds no borrows (closures cannot capture
        // them); what its result borrows comes from its arguments and is
        // tracked at each call (D-038 item 4). A C callback's result is raw.
        TypeKind::Fn { .. } => false,
        TypeKind::CFn { return_ty, .. } => contains_non_string_reference(&return_ty.node),
        _ => false,
    }
}

/// An operator expression in a generic body (`a | b` with `a: T`) is checked
/// per instantiation like a template, not against the declared type here.
fn is_template_operator(expr: &Expr) -> bool {
    matches!(
        strip_expr_groups(expr).node,
        ExprKind::Binary { .. } | ExprKind::Unary { op: UnaryOpKind::Neg | UnaryOpKind::Not, .. }
    )
}

fn contains_owned_function_value(ty: &TypeKind) -> bool {
    match ty {
        TypeKind::Fn { .. } => true,
        TypeKind::Named { type_args, .. } => type_args
            .iter()
            .any(|argument| contains_owned_function_value(&argument.node)),
        TypeKind::Array { elem_ty, .. }
        | TypeKind::Slice { elem_ty }
        | TypeKind::FlexibleArray { elem_ty }
        | TypeKind::Ref { inner: elem_ty }
        | TypeKind::MutRef { inner: elem_ty }
        | TypeKind::RawPtr { inner: elem_ty, .. } => contains_owned_function_value(&elem_ty.node),
        TypeKind::CFn { params, return_ty } => {
            params
                .iter()
                .any(|parameter| contains_owned_function_value(&parameter.node))
                || contains_owned_function_value(&return_ty.node)
        }
        _ => false,
    }
}

/// Whether `ty` holds a Quazi function value where its environment cannot
/// live: inside a C flexible array member, or (`indirect`: declared fields,
/// payloads and type arguments) a C function pointer type. A closure held
/// directly, in a fixed array, or as a type argument of a generic struct,
/// enum or contiguous container (`Option[fn() T]`, `Array[fn() T]`) is owned
/// and destroyed by its holder (plan items 39, 41, 42); behind a reference,
/// slice or raw pointer it is borrowed (D-038 item 8).
fn contains_unsupported_function_value(ty: &TypeKind, indirect: bool) -> bool {
    match ty {
        TypeKind::Fn { .. } => false,
        // Contiguous containers (`Array[fn() T]`) destroy their elements
        // and move them out by `remove` (plan item 42).
        TypeKind::Named { type_args, .. } => type_args
            .iter()
            .any(|argument| contains_unsupported_function_value(&argument.node, indirect)),
        // A fixed array owns and destroys its elements (`a[i] = f` destroys
        // the replaced one).
        TypeKind::Array { elem_ty, .. } => contains_unsupported_function_value(&elem_ty.node, indirect),
        // A variadic slice owns its closures (its callee destroys them,
        // plan item 49); a slice parameter borrows them like a reference.
        // Slices, references and raw pointers never own their closures: a
        // `&fn() i32` or `[fn() i32]` field borrows them like any view
        // (D-038 item 8, 2026-12-09).
        TypeKind::Slice { .. } | TypeKind::Ref { .. } | TypeKind::MutRef { .. } | TypeKind::RawPtr { .. } => false,
        // A C function pointer or a C flexible array member cannot carry a
        // closure environment across the C ABI.
        TypeKind::FlexibleArray { .. } => contains_owned_function_value(ty),
        TypeKind::CFn { .. } => indirect && contains_owned_function_value(ty),
        _ => false,
    }
}

fn closure_capture_is_plain_copy(ty: &TypeKind) -> bool {
    matches!(
        ty,
        TypeKind::Bool
            | TypeKind::Int8
            | TypeKind::Int16
            | TypeKind::Int32
            | TypeKind::Int64
            | TypeKind::Uint8
            | TypeKind::Uint16
            | TypeKind::Uint32
            | TypeKind::Uint64
            | TypeKind::Isize
            | TypeKind::Usize
            | TypeKind::Float16
            | TypeKind::Float32
            | TypeKind::Float64
            | TypeKind::RawPtr { .. }
            | TypeKind::CFn { .. }
    )
}

fn closure_owned_value(ty: &TypeKind) -> bool {
    // An owned value a closure takes or returns by value (`String`, structs,
    // enums, generic containers, fixed arrays): the call owns a parameter
    // and destroys it unless moved; a result moves to the caller. A bare
    // `fn` value or trait object is not one; closures inside containers
    // follow `contains_unsupported_function_value` (plan items 39-42).
    match ty {
        // A `fn` value or trait object owns its environment or value like a
        // named function's parameter does (plan item 48).
        TypeKind::Fn { .. } | TypeKind::Dyn { .. } => true,
        TypeKind::Named { .. } => !contains_unsupported_function_value(ty, false),
        // A fixed array owns and destroys its elements, closures included
        // (plan item 42).
        TypeKind::Array { .. } => !contains_unsupported_function_value(ty, false),
        _ => false,
    }
}

/// A borrowed value a closure may take as a parameter or return: a shared
/// or exclusive reference, a `str` view or a slice. Its origins are checked
/// like those of a named function's (plan item 48).
fn closure_borrowed_value(ty: &TypeKind) -> bool {
    matches!(
        ty,
        TypeKind::Ref { .. } | TypeKind::MutRef { .. } | TypeKind::Str | TypeKind::Slice { .. }
    )
}

fn expression_root_ident(expr: &Expr) -> Option<&str> {
    match &expr.node {
        ExprKind::Ident(name) => Some(name),
        ExprKind::Group(inner) => expression_root_ident(inner),
        ExprKind::Field { object, .. } | ExprKind::Index { object, .. } => {
            expression_root_ident(object)
        }
        _ => None,
    }
}

fn expression_is_ident(expr: &Expr, target: &str) -> bool {
    match &expr.node {
        ExprKind::Ident(name) => name == target,
        ExprKind::Group(inner)
        | ExprKind::Try { expr: inner }
        | ExprKind::Cast { expr: inner, .. } => expression_is_ident(inner, target),
        _ => false,
    }
}

fn assignment_ident(expr: &Expr) -> Option<&str> {
    match &expr.node {
        ExprKind::Ident(name) => Some(name),
        ExprKind::Group(inner) => assignment_ident(inner),
        _ => None,
    }
}

/// Whether `expr` may mutate `target`; a method call on `target` mutates it
/// when `mutating_method(method)` says so (closure bodies ask the method's
/// receiver: only an exclusive `&T!` receiver mutates).
/// How a closure body changes one capture (`CaptureCheck`): surely, or by
/// `&p!` written at these spans, which changes the capture unless analysis
/// auto-dereferenced it or lent it on as a shared reference.
#[derive(Clone, Default)]
struct CaptureChanges {
    definite: bool,
    reborrows: Vec<Span>,
}

/// The changes a closure makes to one capture, reported after its body is
/// checked (`Analyzer::report_capture_changes`).
struct CaptureCheck {
    name: String,
    mutable_var: bool,
    /// A parameter: D-044 never lowers it, so moving a change out of the
    /// template does not help; the hint asks for a local `var` copy.
    is_parameter: bool,
    /// Direct changes D-044 did not lower: of a parameter, or of a loop's own
    /// variable in its header.
    direct: CaptureChanges,
    /// Changes in template text, of a `var` or parameter.
    in_placeholder: CaptureChanges,
    /// Direct changes by a closure written inside a placeholder.
    unlowered: CaptureChanges,
    /// An exclusive method receiver or other change left after lowering.
    body: bool,
}

/// The place `expr` names, without parentheses and `*(&..!)` (`*(&r!)` is
/// `r`).
fn bare_place(mut expr: &Expr) -> &Expr {
    loop {
        expr = ungrouped_expr(expr);
        match &expr.node {
            ExprKind::Unary { op: UnaryOpKind::Deref, expr: inner } => match &ungrouped_expr(inner).node {
                ExprKind::Unary { op: UnaryOpKind::RefMut, expr: place } => expr = place,
                _ => return expr,
            },
            _ => return expr,
        }
    }
}

/// The object of a field or element access: `(&p!).f` names `p.f`.
fn borrowed_object(object: &Expr) -> &Expr {
    match &ungrouped_expr(object).node {
        ExprKind::Unary { op: UnaryOpKind::RefMut, expr: place } => place,
        _ => object,
    }
}

/// `expr` without enclosing parentheses.
fn ungrouped_expr(mut expr: &Expr) -> &Expr {
    while let ExprKind::Group(inner) = &expr.node {
        expr = inner;
    }
    expr
}

/// A place inside a closure's capture (`Analyzer::capture_place_type`).
enum CapturePlace {
    /// A part of the captured value, of this type.
    Owned(TypeKind),
    /// A place reached through a reference stored in the captured value.
    ThroughReference,
    Unknown,
}

fn expr_mutates_ident_with(
    expr: &Expr,
    target: &str,
    mutating_method: &dyn Fn(&Expr, &str) -> bool,
    reference: bool,
) -> bool {
    // Through a captured `&T!` (`reference`), only rebinding the capture
    // itself mutates it; writes and `&T!` methods change the referent.
    let rebinds = |place: &Expr| {
        if reference {
            matches!(&bare_place(place).node, ExprKind::Ident(name) if name == target)
        } else {
            expression_root_ident(place) == Some(target)
        }
    };
    match &expr.node {
        ExprKind::Assign {
            target: place,
            value,
        }
        | ExprKind::CompoundAssign {
            target: place,
            value,
            ..
        } => {
            rebinds(place)
                || expr_mutates_ident_with(place, target, mutating_method, reference)
                || expr_mutates_ident_with(value, target, mutating_method, reference)
        }
        ExprKind::IncDec { expr: inner, .. } => {
            rebinds(inner) || expr_mutates_ident_with(inner, target, mutating_method, reference)
        }
        ExprKind::MethodCall {
            object,
            method,
            args,
            named_args,
            ..
        } => {
            (!reference && expression_root_ident(object) == Some(target) && mutating_method(object, method))
                || expr_mutates_ident_with(object, target, mutating_method, reference)
                || args
                    .iter()
                    .any(|argument| expr_mutates_ident_with(argument, target, mutating_method, reference))
                || named_args
                    .iter()
                    .any(|(_, argument)| expr_mutates_ident_with(argument, target, mutating_method, reference))
        }
        ExprKind::Group(inner)
        | ExprKind::Spread(inner)
        | ExprKind::Unary { expr: inner, .. }
        | ExprKind::Cast { expr: inner, .. }
        | ExprKind::Try { expr: inner } => expr_mutates_ident_with(inner, target, mutating_method, reference),
        ExprKind::Binary { left, right, .. } => {
            expr_mutates_ident_with(left, target, mutating_method, reference) || expr_mutates_ident_with(right, target, mutating_method, reference)
        }
        ExprKind::Call {
            callee,
            args,
            named_args,
            ..
        } => {
            expr_mutates_ident_with(callee, target, mutating_method, reference)
                || args
                    .iter()
                    .any(|argument| expr_mutates_ident_with(argument, target, mutating_method, reference))
                || named_args
                    .iter()
                    .any(|(_, argument)| expr_mutates_ident_with(argument, target, mutating_method, reference))
        }
        ExprKind::Field { object, .. } => expr_mutates_ident_with(object, target, mutating_method, reference),
        ExprKind::StructInit { fields, .. } => fields
            .iter()
            .any(|(_, value)| expr_mutates_ident_with(value, target, mutating_method, reference)),
        ExprKind::Match { scrutinee, arms } => {
            expr_mutates_ident_with(scrutinee, target, mutating_method, reference)
                || arms.iter().any(|arm| {
                    !crate::parser::ast::pattern_all_bindings(&arm.pattern)
                        .iter()
                        .any(|binding| binding == target)
                        && (expr_mutates_ident_with(&arm.expr, target, mutating_method, reference)
                            || arm
                                .guard
                                .as_ref()
                                .is_some_and(|guard| expr_mutates_ident_with(guard, target, mutating_method, reference)))
                })
        }
        ExprKind::ArrayLit(elements) => elements
            .iter()
            .any(|element| expr_mutates_ident_with(element, target, mutating_method, reference)),
        ExprKind::Index { object, indices } => {
            expr_mutates_ident_with(object, target, mutating_method, reference)
                || indices
                    .iter()
                    .any(|index| expr_mutates_ident_with(index, target, mutating_method, reference))
        }
        ExprKind::Closure { params, body, .. } => {
            !params.iter().any(|parameter| parameter == target) && expr_mutates_ident_with(body, target, mutating_method, reference)
        }
        ExprKind::Ident(_) | ExprKind::Literal(_) => false,
    }
}

/// Whether a call of `symbol` formats the literal right before its `...:
/// Display` tail (D-050).
fn has_template_parameter(symbol: &Symbol) -> bool {
    symbol.attributes.iter().any(|attribute| attribute == crate::parser::format::FORMAT_TEMPLATE)
}

pub(super) fn collect_expr_identifiers(expr: &Expr, names: &mut Vec<String>) {
    match &expr.node {
        ExprKind::Ident(name) => names.push(name.clone()),
        // Placeholders of a string literal read values too (D-020).
        ExprKind::Literal(Literal::String(_)) => {
            if let Some(expanded) =
                crate::parser::format::expand_format_call_args(std::slice::from_ref(expr))
            {
                for argument in &expanded.args {
                    collect_expr_identifiers(argument, names);
                }
            }
        }
        ExprKind::Literal(_) => {}
        ExprKind::Group(inner)
        | ExprKind::Spread(inner)
        | ExprKind::Unary { expr: inner, .. }
        | ExprKind::Cast { expr: inner, .. }
        | ExprKind::IncDec { expr: inner, .. }
        | ExprKind::Try { expr: inner } => collect_expr_identifiers(inner, names),
        ExprKind::Binary { left, right, .. } => {
            collect_expr_identifiers(left, names);
            collect_expr_identifiers(right, names);
        }
        ExprKind::Assign { target, value } | ExprKind::CompoundAssign { target, value, .. } => {
            collect_expr_identifiers(target, names);
            collect_expr_identifiers(value, names);
        }
        ExprKind::Call {
            callee,
            args,
            named_args,
            ..
        } => {
            collect_expr_identifiers(callee, names);
            for argument in args {
                collect_expr_identifiers(argument, names);
            }
            for (_, argument) in named_args {
                collect_expr_identifiers(argument, names);
            }
        }
        ExprKind::Field { object, .. } => collect_expr_identifiers(object, names),
        ExprKind::StructInit { fields, .. } => {
            for (_, value) in fields {
                collect_expr_identifiers(value, names);
            }
        }
        ExprKind::MethodCall {
            object,
            args,
            named_args,
            ..
        } => {
            collect_expr_identifiers(object, names);
            for argument in args {
                collect_expr_identifiers(argument, names);
            }
            for (_, argument) in named_args {
                collect_expr_identifiers(argument, names);
            }
        }
        ExprKind::Match { scrutinee, arms } => {
            collect_expr_identifiers(scrutinee, names);
            for arm in arms {
                let mut arm_names = Vec::new();
                collect_expr_identifiers(&arm.expr, &mut arm_names);
                if let Some(guard) = &arm.guard {
                    collect_expr_identifiers(guard, &mut arm_names);
                }
                let bindings = crate::parser::ast::pattern_all_bindings(&arm.pattern);
                arm_names.retain(|name| !bindings.contains(name));
                names.extend(arm_names);
            }
        }
        ExprKind::ArrayLit(elements) => {
            for element in elements {
                collect_expr_identifiers(element, names);
            }
        }
        ExprKind::Index { object, indices } => {
            collect_expr_identifiers(object, names);
            for index in indices {
                collect_expr_identifiers(index, names);
            }
        }
        ExprKind::Closure { params, body, .. } => {
            let mut nested_names = Vec::new();
            collect_expr_identifiers(body, &mut nested_names);
            nested_names.retain(|name| !params.contains(name));
            names.extend(nested_names);
        }
    }
}

/// A match arm yields a reference bound by its pattern from the scrutinee
/// (`Has(r) => r`) or a lexical reference to a place outside the arm; the
/// address of one of the arm's own bindings (`Left(v) => &v`) would escape.
fn arm_yields_place_reference(arm: &MatchArm) -> bool {
    let bindings = crate::parser::ast::pattern_all_bindings(&arm.pattern);
    match &strip_expr_groups(&arm.expr).node {
        ExprKind::Ident(name) if bindings.contains(name) => true,
        // A reference stored in a binding's field (`Some(h): h.r`): the
        // reference itself, which never points into its holder.
        ExprKind::Field { .. } if addressable_place_root(&arm.expr).is_some_and(|root| bindings.iter().any(|binding| binding == root)) => true,
        _ => {
            let root = match &strip_expr_groups(&arm.expr).node {
                ExprKind::Unary { op: UnaryOpKind::Ref | UnaryOpKind::RefMut, expr: place } => addressable_place_root(place),
                _ => addressable_place_root(&arm.expr),
            };
            is_lexical_reference_expr(&arm.expr) && root.is_none_or(|root| !bindings.iter().any(|binding| binding == root))
        }
    }
}

/// Number literals only, also as elements of an array literal and arms of an
/// `if` or `match`: the value has the number type its place declares.
fn is_number_literals(expr: &Expr) -> bool {
    match &expr.node {
        ExprKind::Group(inner) => is_number_literals(inner),
        ExprKind::ArrayLit(elems) => elems.iter().all(is_number_literals),
        ExprKind::Match { arms, .. } => arms.iter().all(|arm| is_number_literals(&arm.expr)),
        _ => {
            crate::evaluation::integer_literal_value(expr).is_some()
                || crate::evaluation::is_float_literal_expression(expr)
        }
    }
}

pub(super) fn strip_expr_groups(expr: &Expr) -> &Expr {
    match &expr.node {
        ExprKind::Group(inner) => strip_expr_groups(inner),
        _ => expr,
    }
}

/// A call whose result refers to named places only: so does a reference bound
/// from a part of the result (`match some(&w) { Some(v): v, None: &w }`).
fn is_lexical_call(expr: &Expr) -> bool {
    matches!(strip_expr_groups(expr).node, ExprKind::Call { .. } | ExprKind::MethodCall { .. }) && is_lexical_reference_expr(expr)
}

fn is_lexical_reference_expr(expr: &Expr) -> bool {
    match &expr.node {
        ExprKind::Ident(_) => true,
        ExprKind::Group(inner) => is_lexical_reference_expr(inner),
        // A reference stored in a field or element of a named place (`t.r`,
        // `refs[0]`, D-038): it borrows what the holder borrows.
        // Also one read out of what a lexical call returned (`d.get_ref(0).r`,
        // `hold(&x).r`, plan C20kl).
        ExprKind::Field { object, name } => {
            addressable_place_root(expr).is_some()
                || match &strip_expr_groups(object).node {
                    // `H { r: &a }.r` is `&a`.
                    ExprKind::StructInit { fields, .. } => {
                        fields.iter().any(|(field, value)| field == name && is_lexical_reference_expr(value))
                    }
                    _ => is_lexical_call(object),
                }
        }
        ExprKind::Index { object, .. } => addressable_place_root(object).is_some(),
        // The reference stored behind a reference (`*rr` of `&&T`).
        ExprKind::Unary { op: UnaryOpKind::Deref, expr: inner } => is_lexical_reference_expr(inner),
        // A payload bound from a named place, or a lexical reference, in
        // every arm (`match e { Has(r) => r, No => &z }`).
        ExprKind::Match { scrutinee, arms } => {
            // Arms binding nothing (`if c { &a } else { &b }`) yield lexical
            // references whatever the scrutinee is.
            arms.iter().all(|arm| {
                crate::parser::ast::pattern_all_bindings(&arm.pattern).is_empty() && is_lexical_reference_expr(&arm.expr)
            }) || (addressable_place_root(scrutinee).is_some()
                // `match &o { Some(ref v): v, None: &d }` (D-047): a borrow
                // of a named place.
                || matches!(
                    &strip_expr_groups(scrutinee).node,
                    ExprKind::Unary { op: UnaryOpKind::Ref | UnaryOpKind::RefMut, expr: place }
                        if addressable_place_root(place).is_some()
                )
                || is_lexical_call(scrutinee))
                && arms.iter().all(|arm| arm_yields_place_reference(arm))
        }
        // `&place`, also `&a[i]` of a fixed array place (plan item 53).
        ExprKind::Unary {
            op: UnaryOpKind::Ref | UnaryOpKind::RefMut,
            expr: inner,
        } => is_named_place_element(inner),
        // A reference returned by a call derives from its reference
        // arguments; their roots must be named places so the ownership pass
        // can keep them borrowed.
        ExprKind::Call { args, named_args, .. } => args
            .iter()
            .chain(named_args.iter().map(|(_, arg)| arg))
            .all(is_simple_call_argument),
        // `first(&a)?`: the reference inside an `Option[&T]`/`Result[&T, E]`
        // a lexical call returned.
        ExprKind::Try { expr: inner } => is_lexical_reference_expr(inner),
        ExprKind::MethodCall { object, args, named_args, .. } => {
            // The receiver may be an element: `q[0].me()` (plan C20kl).
            (is_named_place_element(object)
                // `(&w!).n_mut()`: an explicit borrow of a named place as the
                // receiver is the same as the automatic one of `w.n_mut()`.
                || matches!(
                    strip_expr_groups(object).node,
                    ExprKind::Call { .. }
                        | ExprKind::MethodCall { .. }
                        | ExprKind::Unary { op: UnaryOpKind::Ref | UnaryOpKind::RefMut, .. }
                ) && is_lexical_reference_expr(object))
                && args
                    .iter()
                    .chain(named_args.iter().map(|(_, arg)| arg))
                    .all(is_simple_call_argument)
        }
        _ => false,
    }
}

/// A named place or an element of one (`q`, `t.f`, `q[0]`, `t.f[1][2]`).
fn is_named_place_element(expr: &Expr) -> bool {
    let mut place = strip_expr_groups(expr);
    while let ExprKind::Index { object, .. } = &place.node {
        place = strip_expr_groups(object);
    }
    addressable_place_root(place).is_some()
}

fn is_simple_call_argument(expr: &Expr) -> bool {
    match &expr.node {
        // An aggregate built in place from simple parts carries exactly
        // their references (`take(R { r: &x })`, `first([&a, &b])`).
        ExprKind::StructInit { fields, .. } => fields.iter().all(|(_, field)| is_simple_call_argument(field)),
        ExprKind::ArrayLit(elements) => elements.iter().all(is_simple_call_argument),
        ExprKind::Literal(_) => true,
        // A closure literal borrows exactly what it captures (`apply(|a| a,
        // &x)`, plan item 48); the ownership pass reads its captures.
        ExprKind::Closure { .. } => true,
        // A computed index or count (`a.get_ref(i as usize)`, `xs.get_ref(k
        // + 1)`) built from simple parts; a value it produces (an owned
        // `String` from `s + t`) is a temporary the ownership pass tracks.
        ExprKind::Cast { expr: inner, .. } | ExprKind::Unary { op: UnaryOpKind::Neg | UnaryOpKind::Not, expr: inner } => {
            is_simple_call_argument(inner)
        }
        ExprKind::Binary { left, right, .. } => is_simple_call_argument(left) && is_simple_call_argument(right),
        _ => addressable_place_root(expr).is_some() || is_lexical_reference_expr(expr),
    }
}

pub(super) fn infer_type_subst(
    param_ty: &TypeKind,
    arg_ty: &TypeKind,
    generic_params: &[String],
    subst: &mut std::collections::HashMap<String, TypeKind>,
) {
    if matches!(arg_ty, TypeKind::Error) {
        return;
    }
    match param_ty {
        TypeKind::Named { name, type_args } if type_args.is_empty() => {
            if generic_params.contains(name) {
                subst.entry(name.clone()).or_insert_with(|| arg_ty.clone());
            }
        }
        TypeKind::Named {
            name: pname,
            type_args: pargs,
        } => {
            if let TypeKind::Named {
                name: aname,
                type_args: aargs,
            } = arg_ty
                && pname == aname
            {
                for (pa, aa) in pargs.iter().zip(aargs.iter()) {
                    infer_type_subst(&pa.node, &aa.node, generic_params, subst);
                }
            }
        }
        TypeKind::Slice { elem_ty } => match arg_ty {
            // `[T]` against a slice `[X]` or a lent fixed array `&[X; N]`
            // binds `T = X` (it bound `T = [X]`: plan C28).
            TypeKind::Slice { elem_ty: arg_elem } => {
                infer_type_subst(&elem_ty.node, &arg_elem.node, generic_params, subst);
            }
            TypeKind::Ref { inner } | TypeKind::MutRef { inner }
                if matches!(&inner.node, TypeKind::Array { .. }) =>
            {
                if let TypeKind::Array { elem_ty: arg_elem, .. } = &inner.node {
                    infer_type_subst(&elem_ty.node, &arg_elem.node, generic_params, subst);
                }
            }
            // Variadic param: Slice { elem_ty: T } matched against individual arg types.
            _ => infer_type_subst(&elem_ty.node, arg_ty, generic_params, subst),
        },
        TypeKind::Array { elem_ty, .. } => {
            // `[T; N]` against a fixed array `[X; N]` binds `T = X` (it
            // bound `T = [X; N]`, so no call inferred it: plan C20fl).
            if let TypeKind::Array { elem_ty: arg_elem, .. } = arg_ty {
                infer_type_subst(&elem_ty.node, &arg_elem.node, generic_params, subst);
            }
        }
        TypeKind::Ref { inner } => {
            if let TypeKind::Ref { inner: arg_inner } | TypeKind::MutRef { inner: arg_inner } =
                arg_ty
            {
                infer_type_subst(&inner.node, &arg_inner.node, generic_params, subst);
            }
        }
        TypeKind::MutRef { inner } => {
            if let TypeKind::MutRef { inner: arg_inner } = arg_ty {
                infer_type_subst(&inner.node, &arg_inner.node, generic_params, subst);
            }
        }
        // `*T` against `*X`, `*X!` or a lent `&x` binds `T = X` (C20fl review
        // 2: `is_null(p)` bound nothing); `*T!` takes only exclusive ones.
        TypeKind::RawPtr { inner, exclusive } => match arg_ty {
            TypeKind::RawPtr { inner: arg_inner, exclusive: arg_exclusive } if *arg_exclusive || !exclusive => {
                infer_type_subst(&inner.node, &arg_inner.node, generic_params, subst);
            }
            TypeKind::MutRef { inner: arg_inner } => {
                infer_type_subst(&inner.node, &arg_inner.node, generic_params, subst);
            }
            TypeKind::Ref { inner: arg_inner } if !exclusive => {
                infer_type_subst(&inner.node, &arg_inner.node, generic_params, subst);
            }
            _ => {}
        },
        TypeKind::Fn { params, return_ty } | TypeKind::CFn { params, return_ty } => {
            if let TypeKind::Fn {
                params: arg_params,
                return_ty: arg_return,
            }
            | TypeKind::CFn {
                params: arg_params,
                return_ty: arg_return,
            } = arg_ty
                && params.len() == arg_params.len()
            {
                for (param, arg) in params.iter().zip(arg_params) {
                    infer_type_subst(&param.node, &arg.node, generic_params, subst);
                }
                infer_type_subst(&return_ty.node, &arg_return.node, generic_params, subst);
            }
        }
        _ => {}
    }
}

/// Build a mangled name for a monomorphized function: `fn_name.<type1>.<type2>`
pub(crate) fn mangle_monomorphized(name: &str, type_args: &[TypeKind]) -> String {
    let type_suffix: Vec<String> = type_args
        .iter()
        .map(|t| format!("{}", t).replace(|c: char| !c.is_alphanumeric(), "_"))
        .collect();
    format!("{}<{}>", name, type_suffix.join(","))
}

/// The type behind any references and raw pointers: the type whose name
/// `type_kind_base_name` reports, so trait impls found by that name are
/// checked against it.
fn without_references(ty: &TypeKind) -> &TypeKind {
    match ty {
        TypeKind::Ref { inner } | TypeKind::MutRef { inner } | TypeKind::RawPtr { inner, .. } => {
            without_references(&inner.node)
        }
        other => other,
    }
}

/// `&dyn Trait` and `&dyn Trait!` call trait methods like `dyn Trait`: the
/// referenced trait object, otherwise the type itself.
fn dyn_through_reference(ty: &TypeKind) -> TypeKind {
    match ty {
        TypeKind::Ref { inner } | TypeKind::MutRef { inner }
            if matches!(inner.node, TypeKind::Dyn { .. }) =>
        {
            inner.node.clone()
        }
        other => other.clone(),
    }
}

/// Whether `ty` mentions any of the type parameter names in `params`.
fn type_mentions_any(ty: &TypeKind, params: &[String]) -> bool {
    match ty {
        TypeKind::Named { name, type_args } => {
            (type_args.is_empty() && params.contains(name))
                || type_args.iter().any(|arg| type_mentions_any(&arg.node, params))
        }
        TypeKind::Ref { inner }
        | TypeKind::MutRef { inner }
        | TypeKind::RawPtr { inner, .. }
        | TypeKind::FlexibleArray { elem_ty: inner }
        | TypeKind::Slice { elem_ty: inner }
        | TypeKind::Array { elem_ty: inner, .. } => type_mentions_any(&inner.node, params),
        TypeKind::Fn { params: fn_params, return_ty } | TypeKind::CFn { params: fn_params, return_ty } => {
            fn_params.iter().any(|param| type_mentions_any(&param.node, params))
                || type_mentions_any(&return_ty.node, params)
        }
        _ => false,
    }
}
